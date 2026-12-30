# Releasing

`.github/workflows/release.yml` turns a version tag into a draft release. Nobody can install or update to it until a person publishes the draft. If there is a signing key, that person signs the draft first, on their own computer.

## Before the first release

1. **Read the licenses** that `workctl licenses` prints. Every copy and every release has them, as described [below](#the-licenses).
2. **Get CI green on Linux, macOS and Windows**, for the commit that you are going to tag. It runs for every pull request and every change to `main`. Sometimes GitHub has no Mac free, and the job for `macos-15` ends after 15 minutes without a single step. That says nothing about workctl. Choose **Re-run failed jobs**. The release workflow is another one and has never run. It also builds for Linux on arm64 and for Intel Macs, where workctl has never been compiled.
3. **Protect what people download.** In the settings of the repository:
   - Under **Rulesets**, a branch ruleset for `main` that restricts deletions, blocks force pushes and requires a pull request with **0** approvals. With one or more, somebody who works alone cannot merge.
   - A tag ruleset for `v*` that restricts creations, updates and deletions, with **Repository admin** in the bypass list. Without that entry nobody can push a version tag.
   - Under **General**, in the section *Releases*, **Enable release immutability**, so that nobody can replace a published file or move its tag. It applies to releases that are published afterwards.
4. **Decide about a signing key**, described in the next section. You can publish without one. Then nobody can have automatic updates, and a manual update shows only that the download is not damaged, not who made it.

The first release is 0.2.0. Builds from before it call themselves 0.1.0 or 0.2.0, and the number does not say what they can do. Some of those with 0.1.0 do not know the number of the ledger format and can write to a ledger that 0.2.0 has upgraded. So ask people to replace all of them.

## The signing key

The checksums in a release come from the same place as its binaries. Somebody who takes over the GitHub account can replace both. A [minisign](https://jedisct1.github.io/minisign/) signature of `SHA256SUMS` closes that gap, because the key for it is never on GitHub. `crates/workctl/release-key.pub` holds the public half and is compiled into the binary. **The file is empty today.** Until the owner has created a key and made a release with it, `workctl update` says that it checked for damage only, `update --auto on` is refused, and no copy updates by itself.

Only the owner creates the key:

1. Install minisign on your own computer and run this in a folder outside every repository. It asks for a password. Use a strong one.

   ```sh
   minisign -G -p workctl.pub -s workctl.key
   ```
2. Keep `workctl.key` off GitHub: not in a repository, not as an Actions secret, not in a workflow. Whoever can read it there can sign as you, and the signature proves nothing. Keep a copy offline, and the password somewhere else.
3. Replace the content of `crates/workctl/release-key.pub` with that of `workctl.pub`, both lines. Commit it, and make the next release with it. `cargo test` fails if the key is damaged.

From that release on, installed copies refuse a release without a valid signature, so every later release must be signed. Copies from before still update without one. They cannot check the release that brings the key either, so people who want to be sure check that one [by hand](installing.md#what-the-checks-prove).

## The licenses

`crates/workctl/src/licenses/notices.txt` has the licenses of workctl and the notices of everything in the released programs. It is compiled into the program, which prints it with `workctl licenses`, and the release workflow adds it to the draft as `LICENSES.txt`. `cargo test` fails if it does not fit the locked dependencies, the fonts or the Rust version of the release workflow. Then write it again, with that Rust version, and read what changed:

```sh
cargo run --locked --example licenses
```

The text for musl, `crates/workctl/src/licenses/musl.txt`, is the file `COPYRIGHT` of musl 1.2.5. No test notices when Rust moves to another version of musl, so compare it when you change the Rust version.

## Every release

1. Set `version` in `Cargo.toml`, run `cargo build` to update `Cargo.lock`, [write the licenses again](#the-licenses) if the tests ask for it, and give the version a section in `CHANGELOG.md`. **Raise the series** (0.2 to 0.3, or 1.x to 2.0) if old and new binaries must not share a ledger, or if commands change in a way that breaks callers. Automatic updates rely on this.
2. Merge to `main` and wait for CI.
3. Tag that commit and push the tag: `git tag v0.2.0 && git push origin v0.2.0`.
4. The workflow checks the tag, repeats CI, tests workctl and builds it on five systems, installs each binary with the real installer, and creates a draft with the licenses and checksums.
5. Download the draft to your computer, check it, and try the binary for your system:

   ```sh
   gh release download v0.2.0 --repo mohamedrchalal/workctl --dir workctl-0.2.0
   cd workctl-0.2.0
   sha256sum --check SHA256SUMS     # macOS: shasum -a 256 -c SHA256SUMS
   ```
6. **If there is a signing key, sign the draft before you publish it.** With release immutability you cannot add the signature later, and copies with a key would refuse the release.

   ```sh
   minisign -S -s <PATH TO>/workctl.key -m SHA256SUMS -x SHA256SUMS.minisig -t "workctl 0.2.0"
   minisign -V -p <CHECKOUT>/crates/workctl/release-key.pub -m SHA256SUMS -x SHA256SUMS.minisig
   gh release upload v0.2.0 SHA256SUMS.minisig --repo mohamedrchalal/workctl
   ```

   Keep `-x`: updates look for exactly this name, and newer versions of minisign choose another one for some keys. One signature is enough, because `SHA256SUMS` lists every other file.
7. Publish the draft as the latest release. From then on, `workctl update` finds it. Copies with a signing key and automatic updates install it by themselves, if it is of the same series.

Your signature says that you approve these files. It does not say that GitHub built them from the tagged commit. Check that for every binary before you sign or publish. `--source-digest` takes the commit that you tagged, in full:

```sh
gh attestation verify <FILE> --repo mohamedrchalal/workctl \
  --signer-workflow mohamedrchalal/workctl/.github/workflows/release.yml \
  --source-ref refs/tags/v0.2.0 --source-digest <COMMIT>
```

For the first release, also remove the "not available yet" notes in the README and in [Installing](installing.md).

## Replacing the key

A copy trusts only the key it was built with. So the release that brings the new key must still be signed with the old one:

1. Create the new key as above and put its public half into `crates/workctl/release-key.pub`.
2. Release that version and sign it with the **old** key. The second command in step 6 fails for this one release, because it checks with the new key. Use the old public key there.
3. Sign every later release with the new key. Destroy the old one when nobody needs it.

Copies that skipped the version from step 2 refuse everything after it, and do not update by themselves any more. They need `workctl update --to <THAT VERSION>` first, and then `workctl update`. Name that version in the release notes from then on.

**If the key is lost**, copies that trust it cannot update any more. Put a new key into the next release and ask people to delete `workctl` from `~/.workctl/bin` and run the installer again.

**If the key was stolen**, do the same, and say so publicly. Do not rely on a release signed with the old key, because the thief can make one too.

## If a release is bad

Publish a fixed version with a higher number. Users can go back at once with `workctl update --rollback`, and stay there until they unpin. If the bad version raised the ledger format, the version before refuses every ledger that it has upgraded, so in that case the fix has to come forward. To stop new downloads in the meantime, mark an older release as the latest, if there is one. That does not move anyone back.
