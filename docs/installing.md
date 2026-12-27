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
workctl update --auto on       # update by itself; off by default
```

A new binary replaces the old one only if its checksum matches, it starts, and it names the expected version. Otherwise nothing changes. The old one stays beside it as `workctl-previous`. If a new version does not even start, run `~/.workctl/bin/workctl-previous update --rollback`.

**Automatic updates** happen between tasks, after `init` or `finish`, at most once a day. They stay within a series: from 0.2.1 to 0.2.9 but not to 0.3.0, and from 1.2 to 1.9 but not to 2.0. A new series may change the ledger, and old and new binaries must not share one, so you choose that moment yourself. A failed update prints a note and does not affect your command.

A copy that you built or installed another way never updates itself.

## What the checks prove

The checksum shows that the file is the one listed in the release. It does not show who built the release: someone who can publish releases can replace both. If the repository is public, releases also carry a build attestation, which you can check with `gh attestation verify <FILE> --repo mohamedrchalal/workctl`. `workctl update` does not check it. The binaries are not signed for Windows or notarized for macOS.

## Uninstall

Delete `~/.workctl` and remove `~/.workctl/bin` from your `PATH`. Ledgers stay in each repository's Git directory.
