# Installing and updating

> **Not available yet.** No release has been published, so these commands have nothing to download. Until then, build workctl as described in the [README](../README.md#install).

## Install

The installer downloads the binary for your system, checks it against the release's `SHA256SUMS`, starts it once, and puts it in `~/.workctl/bin`. It adds that directory to your `PATH`. You need neither Rust nor a compiler.

| System | Binary |
| --- | --- |
| Windows | x86_64, which also runs on Windows 11 on Arm |
| macOS | Apple silicon and Intel |
| Linux | x86_64 and arm64, statically linked |

While the repository is private, you need access to it and the [GitHub CLI](https://cli.github.com), logged in with `gh auth login`:

```sh
# Linux and macOS
gh release download --repo mohamedrchalal/workctl --pattern install.sh --output - | sh
```

```powershell
# Windows
gh release download --repo mohamedrchalal/workctl --pattern install.ps1 --output - | Out-String | Invoke-Expression
```

If the repository becomes public, `curl` is enough:

```sh
curl -fsSL https://github.com/mohamedrchalal/workctl/releases/latest/download/install.sh | sh
```

| Variable | Effect |
| --- | --- |
| `WORKCTL_VERSION=0.2.1` | Install this version and stay on it |
| `WORKCTL_HOME=<DIR>` | Install into `<DIR>/bin` |
| `WORKCTL_NO_MODIFY_PATH=1` | Leave your `PATH` alone |
| `WORKCTL_RELEASE_URL=<URL>` | Download from a mirror. Also used by `workctl update` |

## Update

```sh
workctl update --check         # what is installed and what is available
workctl update                 # install the latest version
workctl update --to 0.2.1      # install this version and stay on it
workctl update --rollback      # go back to the version before, and stay on it
workctl update --unpin         # stop staying on one version
workctl update --auto on       # update by itself; off by default, and only with a signing key
```

A new binary replaces the old one only if its checksum matches, it starts, and it names the expected version. A copy that was built with a signing key also requires a valid signature. Otherwise nothing changes. The old one stays beside it as `workctl-previous`. If a new version does not even start, run `~/.workctl/bin/workctl-previous update --rollback`.

**Ledgers.** `--to` and `--rollback` say so if the other version uses a different ledger format, or is too old to report one. They do not refuse. A version with a lower format refuses ledgers that a newer one has written. A version that reports none does not notice the difference and can damage them.

**Automatic updates** happen between tasks, after `init` or `finish`, at most once a day. They need a copy that can check who signed a release. Copies without a signing key refuse `--auto on`, and that is every copy until the project has a key. An automatic update ends within 30 seconds: after 20 it stops waiting, and uses the rest to end the programs it started. If that is not enough, the installed version stays, and the next attempt is a day later. They stay within a series: from 0.2.1 to 0.2.9 but not to 0.3.0, and from 1.2 to 1.9 but not to 2.0. A new series may change the ledger, and old and new binaries must not share one, so you choose that moment yourself. A failed update prints a note and does not affect your command.

A copy that you built or installed another way never updates itself.

### If something went wrong

**An update was interrupted.** The next `workctl update` command of any kind repairs it and says what it did. On Windows, `workctl` can be missing after an interruption. Then start the repair from the previous copy:

```powershell
& "$HOME\.workctl\bin\workctl-previous.exe" update --check
```

If the repair undoes an update, `--rollback` stops there instead of going back one more version. It also stops if the interrupted command had already put the previous version back, because that can have been the same rollback. The message says which version `workctl` is now. Run `--rollback` again if you want the other one, or `workctl update --to <VERSION>` to stay on this one.

**`update.json` is damaged.** The message names the file and the problem. Correct it, or replace its content with `{}`, which means no pin and no automatic updates. You can also delete `workctl` from the directory and run the installer again. Everything except `workctl update` works in the meantime.

**`workctl-old-…` files.** Windows cannot delete a program that is running, such as a dashboard. Updates move it aside under this name, and a later one deletes it.

## What the checks prove

| Check | Made by | What it shows |
| --- | --- | --- |
| Checksum | the installers and `workctl update` | The file is the one listed in the release. It does not show who made the release: someone who can publish releases can replace both. |
| Signature | `workctl update`, in copies built with a signing key | The owner approved the release, with a key that is not on GitHub. |
| Build attestation, only if the repository is public | you, with `gh attestation verify <FILE> --repo mohamedrchalal/workctl` | GitHub built the file from this repository. |

**There is no signing key yet.** Until there is one, `workctl update` checks for damage only, and says so. `workctl update --check` shows whether your copy has a key and whether the latest release is signed.

**The installers never check a signature.** A shell has no means to do that without another program, so the first installation relies on GitHub and the checksum. Once releases are signed, you can check the first one yourself with [minisign](https://jedisct1.github.io/minisign/), before you run anything. Take `release-key.pub` from a place you trust, such as a checkout you already have, and not from the release:

```sh
gh release download --repo mohamedrchalal/workctl --dir workctl-release
cd workctl-release
minisign -V -p <PATH TO>/release-key.pub -m SHA256SUMS -x SHA256SUMS.minisig
sha256sum --check SHA256SUMS     # macOS: shasum -a 256 -c SHA256SUMS
```

The binaries are not signed for Windows or notarized for macOS.

## Uninstall

Delete `~/.workctl` and remove `~/.workctl/bin` from your `PATH`. Ledgers stay in each repository's Git directory.
