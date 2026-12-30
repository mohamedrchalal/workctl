# Releasing

`.github/workflows/release.yml` turns a version tag into a draft release. The installers and `workctl update` do not find it until a person publishes the draft. The tag and its source can be seen as soon as the tag is pushed, and so can the files of the build, by anyone with a GitHub login. If there is a signing key, that person signs the draft first, on their own computer.

## What a release relies on

The first release is 0.2.0. Look at these points before each one:

1. **Read the licenses** that `workctl licenses` prints. Every copy and every release has them, as described [below](#the-licenses).
2. **Get CI green on Linux, macOS and Windows**, for the commit that you are going to tag. It is scheduled for every pull request and every change to `main`. Sometimes GitHub has no Mac free, and cancels the job for `macos-15` after 15 minutes without a single step. That says nothing about workctl, but such a commit is not tested. Open the run and choose **Re-run jobs**, **Re-run failed jobs**. If that leaves the cancelled job out, choose **Re-run all jobs**. Both test the same commit again. The release workflow is another one. It alone tests workctl on Linux on arm64 and on Intel Macs.
3. **Protect what people download.** In the settings of the repository:
   - Under **Rulesets**, a branch ruleset for `main` that restricts deletions, blocks force pushes and requires a pull request with **0** approvals. With one or more, somebody who works alone cannot merge.
   - A tag ruleset for `v*` that restricts creations, updates and deletions, with **Repository admin** in the bypass list. Click **Add bypass**, tick **Repository admin** and click **Add Selected**. Before you click **Create**, look that the list shows *Repository admin* with *Always allow*. Without that entry nobody can push a version tag, not even the owner.
   - Under **General**, in the section *Releases*, **Enable release immutability**, so that nobody can replace a published file or move its tag. It applies to releases that are published afterwards.
4. **Decide about a signing key**, described in the next section. You can publish without one. Then nobody can have automatic updates, and a manual update shows only that the download is not damaged, not who made it.

Builds from before 0.2.0 call themselves 0.1.0 or 0.2.0, and the number does not say what they can do. Some of them do not look at the number of the ledger format and can write to a ledger that 0.2.0 has upgraded. So ask people to replace all of them.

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

1. Set `version` in `Cargo.toml`, run `cargo build` to update `Cargo.lock`, [write the licenses again](#the-licenses) if the tests ask for it, and give the version a section in `CHANGELOG.md`, without a date. Between this step and the last one, days can pass, and everybody can read `main`. So the documents must not name a download that does not exist yet. **Raise the series** (0.2 to 0.3, or 1.x to 2.0) if old and new binaries must not share a ledger, or if commands change in a way that breaks callers. Automatic updates rely on this.
2. Merge the pull request to `main`. Read its merge commit from GitHub, and wait until CI is green for exactly that one. The newest run on `main` can belong to another commit. Write down all 40 characters:

   ```sh
   commit=$(gh pr view <NUMBER> --repo mohamedrchalal/workctl --json mergeCommit --jq .mergeCommit.oid)
   gh run list --repo mohamedrchalal/workctl --workflow ci.yml --event push --commit "${commit:?not merged}" --json headSha,status,conclusion
   ```
3. Tag exactly that commit and push the tag: `git tag v0.2.0 <COMMIT> && git push origin v0.2.0`.
4. The workflow checks the tag, repeats CI, tests workctl and builds it on five systems, installs each binary with the real installer, and creates a draft with the licenses and checksums.
5. **Check the draft before you start anything from it.** Put the SHA from step 2, the version and the program for your system into this block, and paste it into Bash, on Windows into Git Bash. It downloads the draft into a new folder in your temporary folder, another one each time, and says where that is. It expects exactly nine files, and GitHub has to confirm for each of them that the release workflow made it from that commit and that tag. Then it compares the checksums. Only then does it start the program, to compare its version and its licenses. It stops at the first fault. If your Mac has no `sha256sum`, write `shasum -a 256` in its place.

   ```sh
   (
     set -euo pipefail
     commit=PUT_THE_FULL_COMMIT_HERE
     version=0.2.0
     program=workctl-$version-windows-x86_64.exe   # the one for your system
     repo=mohamedrchalal/workctl
     export LC_ALL=C
     stop() { echo "STOP: $*. Start nothing from this draft and do not publish it." >&2; exit 1; }

     [[ $commit =~ ^[0-9a-f]{40}$ ]] || stop "commit= needs all 40 characters"
     tagged=$(gh api "repos/$repo/commits/tags/v$version" --jq .sha) || stop "cannot read the tag"
     [ "$tagged" = "$commit" ] || stop "the tag is on $tagged"

     folder=$(mktemp -d) || stop "it needs a new folder"
     cd "$folder"
     echo "The draft goes to $folder"
     gh release download "v$version" --repo "$repo" || stop "the download failed"
     programs=$(printf "workctl-$version-%s\n" linux-aarch64 linux-x86_64 macos-aarch64 macos-x86_64 windows-x86_64.exe)
     listed=$(printf '%s\n' LICENSES.txt install.ps1 install.sh "$programs")
     [ "$(ls -A | sort)" = "$(printf '%s\n' SHA256SUMS "$listed" | sort)" ] || stop "these are not the nine files"

     for file in *; do
       gh attestation verify "$file" --repo "$repo" --source-digest "$commit" \
         --source-ref "refs/tags/v$version" \
         --signer-workflow "$repo/.github/workflows/release.yml" || stop "$file has no valid attestation"
     done
     [ "$(sed 's/^[0-9a-f]* [ *]//' SHA256SUMS | sort)" = "$(sort <<< "$listed")" ] || stop "SHA256SUMS lists other files"
     sha256sum --check --strict SHA256SUMS || stop "a checksum is wrong"

     chmod +x "$program"
     named=$("./$program" --version) || stop "the program ended with an error"
     [ "$named" = "workctl $version" ] || stop "the program names another version"
     "./$program" licenses | cmp - LICENSES.txt || stop "the program shows other licenses"
     echo "All nine files in $folder are right, and the program starts."
   )
   ```
6. **If there is a signing key, sign the draft before you publish it**, in the folder that step 5 named. With release immutability you cannot add the signature later, and copies with a key would refuse the release.

   ```sh
   minisign -S -s <PATH TO>/workctl.key -m SHA256SUMS -x SHA256SUMS.minisig -t "workctl 0.2.0"
   minisign -V -p <CHECKOUT>/crates/workctl/release-key.pub -m SHA256SUMS -x SHA256SUMS.minisig
   gh release upload v0.2.0 SHA256SUMS.minisig --repo mohamedrchalal/workctl
   ```

   Keep `-x`: updates look for exactly this name, and newer versions of minisign choose another one for some keys. One signature is enough, because `SHA256SUMS` lists every other file.
7. Publish the draft as the latest release. From then on, `workctl update` finds it. Copies with a signing key and automatic updates install it by themselves, if it is of the same series.
8. Now give the version its date in `CHANGELOG.md`, and correct what the documents say about the version to download, such as the tag in the README. This is a pull request of its own.

Your signature says that you approve these files. It does not say that GitHub built them from the tagged commit. Step 5 checks that.

## If the release workflow fails

**Because no Mac was free:** keep the tag and run the jobs again, as [described above](#what-a-release-relies-on). If the job that makes the draft had already started, delete an unfinished draft first.

**Because something has to be corrected:** the tag has to go, but only in this order.

1. Open the run and make sure that it has ended. If not, choose **Cancel workflow** and wait until it says that it is cancelled. Otherwise it can still make a draft.
2. Look at the releases. The version must be missing there or be marked as *Draft*. **If it is published, leave the tag and the release alone** and publish a higher version.
3. Delete the draft, if there is one. Then delete the tag: `git push origin --delete v0.2.0` and `git tag -d v0.2.0`.
4. Correct the fault and start again at step 2 of *Every release*, with a review and CI for the new commit.

People may have seen the old tag, its source and its build files, and attestations for those files stay. They do not fit the new commit, so step 5 refuses them.

## Replacing the key

A copy trusts only the key it was built with. So the release that brings the new key must still be signed with the old one:

1. Create the new key as above and put its public half into `crates/workctl/release-key.pub`.
2. Release that version and sign it with the **old** key. The second command in step 6 fails for this one release, because it checks with the new key. Use the old public key there.
3. Sign every later release with the new key. Destroy the old one when nobody needs it.

Copies that skipped the version from step 2 refuse everything after it, and do not update by themselves any more. They need `workctl update --to <THAT VERSION>` first, and then `workctl update`. Name that version in the release notes from then on.

**If the key is lost**, copies that trust it cannot update any more. Put a new key into the next release and ask people to delete `workctl`, or `workctl.exe` on Windows, from `~/.workctl/bin` and run the installer again.

**If the key was stolen**, do the same, and say so publicly. Do not rely on a release signed with the old key, because the thief can make one too.

## If a release is bad

Publish a fixed version with a higher number. Whoever had an earlier version can go back at once with `workctl update --rollback`, and stays there until they unpin. After a first installation there is no earlier version: those users wait for the fix, or delete `workctl`, or `workctl.exe` on Windows, from `~/.workctl/bin`. If the bad version raised the ledger format, the version before refuses every ledger that it has upgraded, so in that case the fix has to come forward. To stop new downloads in the meantime, mark an older release as the latest, if there is one. That does not move anyone back.
