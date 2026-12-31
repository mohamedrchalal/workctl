# Installing and updating

> **There is no download yet.** The commands on this page work from the moment when the first version is on the [releases page](https://github.com/mohamedrchalal/workctl/releases). Until then, build workctl as described in the [README](../README.md#quickstart).

## Install

The installer downloads the binary for your system, checks it against the release's `SHA256SUMS`, starts it once, and puts it in `~/.workctl/bin`. You need neither Rust nor a compiler.

It puts that directory at the front of your `PATH`, so that a copy from Cargo or another tool does not run in its place. On Windows it changes the `PATH` of your user account; the one of the system still comes first. On Linux and macOS it adds a line to the profile that your shell already reads. It changes no profile if the directory is on your `PATH` already, even behind others, if it does not know your shell, such as fish, or if it cannot write the profile. If a new terminal would then run another copy, or none, it tells you what to change.

In the end it names every other `workctl` that it finds on your `PATH`, and says which one a new terminal will run. It does not replace an installed copy: that is what `workctl update` is for.

| System | Binary |
| --- | --- |
| Windows | x86_64 |
| macOS | Apple silicon and Intel |
| Linux | x86_64 and arm64, statically linked |

**What has been tested:** Windows and Linux on x86_64, and macOS on Apple silicon. **On Linux on Arm and on Intel Macs, workctl had never run before 0.2.0.** The workflow that builds a release is the first to run the tests there, so expect surprises. Windows 11 on Arm can run programs for x86_64, but nobody has tried workctl there. The [portability plan](portability-test-plan.md) has the details.

You need no GitHub account. On Windows, run this in PowerShell:

```powershell
irm https://github.com/mohamedrchalal/workctl/releases/latest/download/install.ps1 | iex
```

On macOS and Linux you need `curl`:

```sh
curl -fsSL https://github.com/mohamedrchalal/workctl/releases/latest/download/install.sh | sh
```

You can also download the binary for your system from the [releases](https://github.com/mohamedrchalal/workctl/releases) and put it on your `PATH`, as `workctl.exe` on Windows and as `workctl` on macOS and Linux. There, make it executable with `chmod +x`. `workctl update` works only for a copy that the installer made.

**If you have a copy that was built before the first release**, let the agents finish and then replace it. Its version number does not tell what it can do: such copies call themselves 0.1.0 or 0.2.0. If the installer put it there, delete `workctl` from `~/.workctl/bin` first, or `workctl.exe` on Windows, because an update to the same number changes nothing.

`workctl licenses` prints the licenses of workctl and of everything in it. The release has the same text as `LICENSES.txt`.

| Variable | Effect |
| --- | --- |
| `WORKCTL_VERSION=0.2.0` | Install this version and stay on it |
| `WORKCTL_HOME=<DIR>` | Install into `<DIR>/bin` |
| `WORKCTL_NO_MODIFY_PATH=1` | Leave your `PATH` alone |
| `WORKCTL_RELEASE_URL=<URL>` | Download from a mirror. Also used by `workctl update` |

## Update

```sh
workctl update --check         # what is installed and what is available
workctl update                 # install the latest version
workctl update --to 0.2.0      # install this version and stay on it
workctl update --rollback      # go back to the version before, if there was one, and stay on it
workctl update --unpin         # stop staying on one version
workctl update --auto on       # update by itself; off by default, and refused without a signing key
```

**For now, updates happen only when you run `workctl update`.** The project has no signing key, and workctl does not update by itself without one.

A new binary replaces the old one only if its checksum matches, it starts, and it names the expected version. A copy that was built with a signing key also requires a valid signature. Otherwise nothing changes. The old one stays beside it as `workctl-previous`. If a new version does not even start, run `~/.workctl/bin/workctl-previous update --rollback`.

**Ledgers.** `--to` and `--rollback` say so if the other version uses a different ledger format, or is too old to report one. They do not refuse. A version with a lower format refuses ledgers that a newer one has written. A version that reports none does not notice the difference: it can open a newer ledger and damage it. Only some builds from before the first release do that. Do not use any of those builds in a clone where a newer one has worked.

**Automatic updates do not work yet.** They need releases that are signed, and a copy that was built with the public key to check them. The project has no key so far: `crates/workctl/release-key.pub` is empty, every copy refuses `--auto on`, and a copy in which it was already on installs nothing and says so once a day. The owner has to [create a key and make a release with it](releasing.md#the-signing-key) first.

With a key, they happen between tasks, after `init` or `finish`, at most once a day. An automatic update ends within 30 seconds: after 20 it stops waiting, and uses the rest to end the programs it started. If that is not enough, the installed version stays, and the next attempt is a day later. While you stay on one version, there are none. They stay within a series: from 0.2.1 to 0.2.9 but not to 0.3.0, and from 1.2 to 1.9 but not to 2.0. A new series may change the ledger, and old and new binaries must not share one, so you choose that moment yourself. A failed update prints a note and does not affect your command.

A copy that you built or installed another way never updates itself.

### If something went wrong

**An update was interrupted.** The next `workctl update` command of any kind repairs it, and says what it did and which version `workctl` is now. `workctl update --check` does that and installs nothing. On Windows, `workctl` can be missing after an interruption. Then start the repair from the previous copy:

```powershell
& "$HOME\.workctl\bin\workctl-previous.exe" update --check
```

workctl notes in `update.json` what it is about to install, so it knows afterwards how the change ended:

| Interrupted | What to do |
| --- | --- |
| `workctl update` | Run it again. |
| `update --to` or `--rollback` | Run the same command again. If the version was already in place, that confirms it, and `workctl` stays on it. It never goes back a second step. |
| You changed your mind | `workctl update --unpin`, or `--to` another version. |

`--rollback` after an interrupted `update` or `--to` that did not happen changes nothing and fails, because `workctl` still is the version from before. The message names it. Run `--rollback` again if you want the one before that. After `--unpin`, or after another version was installed, a `--rollback` always counts as a new one.

Only if a version from before these notes was interrupted, workctl may be unable to tell a rollback from an update. `--rollback` then stops and names both ways on.

**`update.json` is damaged.** The message names the file and the problem. Correct it, or replace its content with `{}`, which means no pin and no automatic updates. You can also delete `workctl` from the directory and run the installer again. Everything except `workctl update` works in the meantime.

**`workctl-old-…` files.** Windows cannot delete a program that is running, such as a dashboard. Updates move it aside under this name, and a later one deletes it.

## What the checks prove

| Check | Made by | What it shows |
| --- | --- | --- |
| Checksum | the installers and `workctl update` | The file is the one listed in the release. It does not show who made the release: someone who can publish releases can replace both. |
| Signature | `workctl update`, in copies built with a signing key | The owner approved the release, with a key that is not on GitHub. |
| Build attestation | you, with `gh attestation verify <FILE> --repo mohamedrchalal/workctl --source-ref refs/tags/v<VERSION>` | GitHub built the file from this repository, at the tag of that version. |

**There is no signing key yet.** Until there is one, `workctl update` checks for damage only, and says so. `workctl update --check` shows whether your copy has a key and, if it has one, whether the signature of the latest release is valid.

**The installers never check a signature.** A shell has no means to do that without another program, so the first installation relies on GitHub and the checksum. Once releases are signed, you can check the first one yourself with [minisign](https://jedisct1.github.io/minisign/), before you run anything. Take `release-key.pub` from a place you trust, such as a checkout you already have, and not from the release:

```sh
gh release download v<VERSION> --repo mohamedrchalal/workctl --dir workctl-release &&
cd workctl-release &&
minisign -V -p <PATH TO>/release-key.pub -m SHA256SUMS -x SHA256SUMS.minisig &&
sha256sum --check SHA256SUMS     # macOS: shasum -a 256 -c SHA256SUMS
```

The binaries are not signed for Windows or notarized for macOS.

## Uninstall

Delete `~/.workctl` and remove `~/.workctl/bin` from your `PATH`. Ledgers stay in each repository's Git directory. So does a commit hook from `workctl init --hook`. Without any workctl it still refuses commits in task checkouts, and lets all others pass with a note. To remove it, delete the `pre-commit` file that the note names.
