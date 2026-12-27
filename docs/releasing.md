# Releasing

`.github/workflows/release.yml` turns a version tag into a draft release. Nobody can install or update to it until a person publishes the draft.

## Before the first release

1. **Choose a license** and add its text. `Cargo.toml` says `MIT OR Apache-2.0`, but the repository has no license file and the README says it is undecided. The licenses of the bundled Rust crates should be shipped too. Those of the dashboard fonts already are.
2. **Decide who should be able to download.** While the repository is private, installing takes access and a GitHub login.
3. **Get CI green on Linux and macOS.** workctl has only ever run on Windows. See the [portability plan](portability-test-plan.md).
4. In the repository settings, turn on **release immutability**, so that a published tag or file cannot be replaced, and protect `main` and `v*` tags. Not every plan offers these for private repositories.
5. Check your Actions budget. Private repositories pay for minutes beyond the included ones, and macOS and Windows cost more than Linux.

## Every release

1. Set `version` in `Cargo.toml`, run `cargo build` to update `Cargo.lock`, and give the version a section in `CHANGELOG.md`. **Raise the series** (0.2 to 0.3, or 1.x to 2.0) if old and new binaries must not share a ledger, or if commands change in a way that breaks callers. Automatic updates rely on this.
2. Merge to `main` and wait for CI.
3. Tag that commit and push the tag: `git tag v0.2.0 && git push origin v0.2.0`.
4. The workflow checks the tag, repeats CI, builds and tests five binaries, installs each one with the real installer, and creates a draft with checksums.
5. Try the draft's binaries, then publish it as the latest release. From then on, automatic updates pick it up.

For the first release, also remove the "not available yet" notes in the README and in [Installing](installing.md).

## If a release is bad

Publish a fixed version with a higher number. Users can go back at once with `workctl update --rollback`, and stay there until they unpin. To stop new downloads in the meantime, mark an older release as the latest. That does not move anyone back.
