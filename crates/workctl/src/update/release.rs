//! What a release offers for this system, who vouches for it, and how its files are downloaded.

use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use minisign_verify::{Error as SignatureError, PublicKey, Signature};
use sha2::{Digest, Sha256};

use super::install::Install;
use super::program::{self, Budget};
use crate::{command, fixture};

/// GitHub repository that releases are published in.
const REPOSITORY: &str = "mohamedrchalal/workctl";
/// Replaces the release address, for mirrors and tests. `file://` works.
const RELEASE_URL_VARIABLE: &str = "WORKCTL_RELEASE_URL";
const CHECKSUMS: &str = "SHA256SUMS";
const SIGNATURE: &str = "SHA256SUMS.minisig";
/// The owner's public key. Empty until there is one; see docs/releasing.md.
const COMPILED_KEY: &str = include_str!("../../release-key.pub");

const CHECK_LIMIT: Duration = Duration::from_secs(10);
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(120);

/// A release version. Pre-releases are not supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u64, u64, u64);

impl std::str::FromStr for Version {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, String> {
        let number = |part: &str| {
            let plain = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            plain.then(|| part.parse().ok()).flatten()
        };
        let parts: Vec<Option<u64>> = raw
            .strip_prefix('v')
            .unwrap_or(raw)
            .split('.')
            .map(number)
            .collect();
        match parts[..] {
            [Some(major), Some(minor), Some(patch)] => Ok(Self(major, minor, patch)),
            _ => Err(format!(
                "`{raw}` is not a version; expected something like 0.2.1"
            )),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

impl Version {
    /// Whether both versions promise the same ledger and command behavior: `0.2.x` or `1.x`.
    pub const fn same_series(self, other: Self) -> bool {
        self.0 == other.0 && (self.0 > 0 || self.1 == other.1)
    }
}

/// Version and checksum of the binary for this system in one release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub version: Version,
    asset: String,
    sha256: String,
    /// The `SHA256SUMS` that says so, exactly as it was downloaded. A signature covers all of it.
    sums: String,
}

/// Finds this system's binary in a `SHA256SUMS` file.
fn find_offer(sums: &str) -> Result<Offer> {
    let ending = format!(
        "-{}-{}{}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::consts::EXE_SUFFIX
    );
    let mut offers = sums.lines().filter_map(|line| {
        let (sha256, asset) = line.split_once(char::is_whitespace)?;
        let asset = asset.trim_start_matches([' ', '*']);
        let version = asset
            .strip_prefix("workctl-")?
            .strip_suffix(&ending)?
            .parse()
            .ok()?;
        let hex = sha256.len() == 64 && sha256.bytes().all(|byte| byte.is_ascii_hexdigit());
        hex.then(|| Offer {
            version,
            asset: asset.to_owned(),
            sha256: sha256.to_ascii_lowercase(),
            sums: sums.to_owned(),
        })
    });
    let offer = offers.next().with_context(|| {
        format!(
            "the release has no binary for this system ({} {})",
            std::env::consts::OS,
            std::env::consts::ARCH
        )
    })?;
    ensure!(
        offers.next().is_none(),
        "the release lists more than one binary for this system"
    );
    Ok(offer)
}

/// Returns the key that releases must be signed with, or `None` if this copy was built without one.
// @spec WCTL-UPD-011, WCTL-UPD-012
pub fn trusted_key() -> Result<Option<PublicKey>> {
    read_key(&fixture::release_key().unwrap_or_else(|| COMPILED_KEY.to_owned()))
}

/// Reads a key as `minisign` writes it: a comment line, then the key. A damaged key is an error, so
/// that it is not taken for a build without one.
fn read_key(text: &str) -> Result<Option<PublicKey>> {
    let Some(key) = text.lines().map(str::trim).rfind(|line| !line.is_empty()) else {
        return Ok(None);
    };
    PublicKey::from_base64(key)
        .map(Some)
        .context("the signing key that this copy was built with is damaged")
}

/// Checks that the owner of `key` signed `sums`.
fn check_signature(key: &PublicKey, sums: &str, signature: &str) -> Result<()> {
    let signature =
        Signature::decode(signature).context("the signature is not one that minisign makes")?;
    match key.verify(sums.as_bytes(), &signature, false) {
        Ok(()) => Ok(()),
        Err(SignatureError::UnexpectedKeyId | SignatureError::UnexpectedAlgorithm) => bail!(
            "it is signed with another key than the one that this copy trusts; if the release notes say that the key was replaced, install the version that they name first, with `workctl update --to <VERSION>`"
        ),
        Err(error) => Err(error).context("the signature does not belong to this SHA256SUMS"),
    }
}

/// Where releases come from, and how long that may take.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub install: &'a Install,
    pub budget: Budget,
}

impl Source<'_> {
    /// Reads what a release, or the latest one, offers.
    pub fn look_up(self, release: Option<Version>) -> Result<Offer> {
        let offer = find_offer(&self.read(release, CHECKSUMS, "sums")?)?;
        if let Some(wanted) = release {
            ensure!(
                offer.version == wanted,
                "the release v{wanted} contains version {}",
                offer.version
            );
        }
        Ok(offer)
    }

    /// Checks who vouches for an offer. The signature is fetched by version, so that it belongs to
    /// the same release even if a newer one appears now.
    // @spec WCTL-UPD-011
    pub fn verify(self, offer: &Offer, key: &PublicKey) -> Result<()> {
        self.read(Some(offer.version), SIGNATURE, "minisig")
            .and_then(|signature| check_signature(key, &offer.sums, &signature))
            .with_context(|| {
                format!(
                    "the release v{} has no valid signature, and this copy installs only signed ones",
                    offer.version
                )
            })
    }

    /// Downloads the offered binary and compares its checksum.
    // @spec WCTL-UPD-001
    pub fn fetch(self, offer: &Offer, to: &Path) -> Result<()> {
        self.download(Some(offer.version), &offer.asset, to, DOWNLOAD_LIMIT)?;
        let found = sha256_of(to)?;
        ensure!(
            found == offer.sha256,
            "{} does not match its checksum: expected {}, found {found}",
            offer.asset,
            offer.sha256
        );
        make_executable(to)
    }

    /// Downloads a small file and returns its text.
    fn read(self, release: Option<Version>, asset: &str, kind: &str) -> Result<String> {
        let path = self.install.temporary(kind);
        let text = self
            .download(release, asset, &path, CHECK_LIMIT)
            .and_then(|()| {
                fs::read_to_string(&path).with_context(|| format!("{asset} is not a text file"))
            });
        let _ = fs::remove_file(&path);
        text
    }

    /// Downloads one file of a release, or of the latest one, into the install directory.
    ///
    /// `curl` needs no account. While the repository is private only the GitHub CLI can read it,
    /// with the login the user already has.
    fn download(
        self,
        release: Option<Version>,
        asset: &str,
        to: &Path,
        limit: Duration,
    ) -> Result<()> {
        let dir = self.install.dir();
        let mirror = std::env::var(RELEASE_URL_VARIABLE)
            .ok()
            .filter(|url| !url.is_empty());
        let base = mirror
            .clone()
            .unwrap_or_else(|| format!("https://github.com/{REPOSITORY}/releases"));
        let place = release.map_or_else(
            || "latest/download".to_owned(),
            |version| format!("download/v{version}"),
        );
        let protocols = if mirror.is_some() {
            "=https,file"
        } else {
            "=https"
        };
        let mut curl = command::at(Some(dir), "curl");
        curl.args(["--fail", "--silent", "--show-error", "--location"])
            .args(["--proto", protocols, "--proto-redir", "=https"])
            // It also ends by itself, in case workctl is closed while it runs.
            .args(["--connect-timeout", "5", "--max-time"])
            .arg(limit.as_secs().to_string())
            .arg("--output")
            .arg(to)
            .arg(format!("{}/{place}/{asset}", base.trim_end_matches('/')));
        let Err(first) = program::run(self.install, curl, limit, self.budget) else {
            return Ok(());
        };
        if mirror.is_some() {
            bail!("{asset} could not be downloaded: {first:#}");
        }
        let mut gh = command::at(Some(dir), "gh");
        gh.args(["release", "download"]);
        if let Some(version) = release {
            gh.arg(format!("v{version}"));
        }
        gh.args(["--repo", &format!("github.com/{REPOSITORY}")])
            .args(["--pattern", asset, "--clobber", "--output"])
            .arg(to)
            .env("GH_PROMPT_DISABLED", "1");
        match program::run(self.install, gh, limit, self.budget) {
            Ok(_) => Ok(()),
            Err(second) => bail!(
                "{asset} could not be downloaded, with curl ({first:#}) or with the GitHub CLI ({second:#})"
            ),
        }
    }
}

pub fn sha256_of(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        use fmt::Write;
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "keeps one signature for every system"
)]
const fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use minisign::{KeyAlgorithm, KeyPair};

    use super::*;

    fn version(raw: &str) -> Version {
        raw.parse().unwrap_or(Version(0, 0, 0))
    }

    // @spec WCTL-UPD-001
    #[test]
    fn versions_are_three_plain_numbers() {
        assert_eq!("v1.20.3".parse(), Ok(Version(1, 20, 3)));
        assert!(version("0.10.0") > version("0.9.9"));
        for bad in [
            "",
            "1.2",
            "1.2.3.4",
            "1.2.3-rc1",
            "1.+2.3",
            "../1.2.3",
            "vv1.2.3",
        ] {
            assert!(bad.parse::<Version>().is_err(), "{bad}");
        }
    }

    // @spec WCTL-UPD-004
    #[test]
    fn a_series_is_a_minor_version_before_one_and_a_major_version_after() {
        assert!(version("0.2.0").same_series(version("0.2.9")));
        assert!(!version("0.2.0").same_series(version("0.3.0")));
        assert!(version("1.2.0").same_series(version("1.9.0")));
        assert!(!version("1.2.0").same_series(version("2.0.0")));
    }

    // @spec WCTL-UPD-001
    #[test]
    fn the_checksum_file_names_exactly_one_binary_for_this_system() {
        let name = |version: &str| {
            format!(
                "workctl-{version}-{}-{}{}",
                std::env::consts::OS,
                std::env::consts::ARCH,
                std::env::consts::EXE_SUFFIX
            )
        };
        let hash = "AB".repeat(32);
        let other = format!("{hash}  install.sh\n{hash}  workctl-1.2.3-plan9-mips\n");
        let good = format!("{other}{hash}  {}\n", name("1.2.3"));
        let found = find_offer(&good).ok();
        assert_eq!(
            found.map(|offer| (offer.version, offer.sha256)),
            Some((Version(1, 2, 3), hash.to_lowercase()))
        );
        assert!(find_offer(&other).is_err());
        assert!(find_offer(&format!("{good}{hash}  {}\n", name("1.2.4"))).is_err());
        assert!(find_offer(&format!("abcd  {}\n", name("1.2.3"))).is_err());
    }

    // @spec WCTL-UPD-011
    #[test]
    fn the_key_in_the_repository_is_empty_or_usable() {
        assert!(read_key(COMPILED_KEY).is_ok());
        assert!(read_key(" \r\n").is_ok_and(|key| key.is_none()));
        assert!(read_key("untrusted comment: minisign public key").is_err());
        assert!(read_key("RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn").is_err());
    }

    // @spec WCTL-UPD-011
    #[test]
    fn a_signature_by_either_kind_of_minisign_key_is_accepted_only_for_its_text() -> Result<()> {
        for kind in [KeyAlgorithm::Ed25519, KeyAlgorithm::SlhDsa] {
            let pair = KeyPair::generate_unencrypted_keypair(kind)?;
            let key = read_key(&pair.pk.to_box()?.to_string())?.context("a key")?;
            let sign = |text: &str| -> Result<String> {
                let made = minisign::sign(None, &pair.sk, text.as_bytes(), Some("v1.2.3"), None)?;
                Ok(made.to_string())
            };
            let signature = sign("sums")?;
            check_signature(&key, "sums", &signature)?;
            check_signature(&key, "sums", &signature.replace('\n', "\r\n"))?;
            assert!(check_signature(&key, "sums\n", &signature).is_err());
            // The comment is signed too.
            let renamed = signature.replace("v1.2.3", "v1.2.4");
            assert!(check_signature(&key, "sums", &renamed).is_err());
            assert!(check_signature(&key, "sums", "<html>").is_err());

            let other = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)?;
            let other = read_key(&other.pk.to_base64())?.context("a key")?;
            let error = check_signature(&other, "sums", &signature).err();
            assert!(error.is_some_and(|error| error.to_string().contains("another key")));
        }
        Ok(())
    }
}
