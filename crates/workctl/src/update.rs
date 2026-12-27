//! Updates for copies of workctl that the installer made.
//!
//! The installer puts the binary in a directory of its own, next to `update.json`. Without that
//! file nothing here runs, so a copy from Cargo or a package manager is never replaced.
//!
//! A new binary is used only after its SHA-256 matches the release's `SHA256SUMS` and it has
//! started and named the expected version. The replaced one stays as `workctl-previous`.

use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::command;
use crate::db::now_epoch_secs;
use crate::output::{complain, say};

/// GitHub repository that releases are published in.
const REPOSITORY: &str = "mohamedrchalal/workctl";
/// Replaces the release address, for mirrors and tests. `file://` works.
const RELEASE_URL_VARIABLE: &str = "WORKCTL_RELEASE_URL";
const SETTINGS_FILE: &str = "update.json";
const CHECKSUMS: &str = "SHA256SUMS";

const AUTOMATIC_INTERVAL_SECS: i64 = 24 * 60 * 60;
const CHECK_LIMIT: Duration = Duration::from_secs(10);
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(120);
/// Virus scanners can hold a new program for a while when it first starts.
const START_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, clap::Args)]
#[group(id = "action", multiple = false)]
pub struct UpdateArgs {
    /// Report the installed and the latest version, and change nothing.
    #[arg(long, default_value_t = false)]
    check: bool,
    /// Install exactly this version and stay on it.
    #[arg(long, value_name = "VERSION")]
    to: Option<Version>,
    /// Go back to the binary that the last update replaced, and stay on it.
    #[arg(long, default_value_t = false)]
    rollback: bool,
    /// Stop staying on one version.
    #[arg(long, default_value_t = false)]
    unpin: bool,
    /// Turn automatic updates on or off. They are off until you turn them on.
    #[arg(long, value_name = "WHEN")]
    auto: Option<Switch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Switch {
    On,
    Off,
}

/// A release version. Pre-releases are not supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version(u64, u64, u64);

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
    fn running() -> Result<Self> {
        env!("CARGO_PKG_VERSION")
            .parse()
            .map_err(|why: String| anyhow::anyhow!(why))
    }

    /// Whether both versions promise the same ledger and command behavior: `0.2.x` or `1.x`.
    const fn same_series(self, other: Self) -> bool {
        self.0 == other.0 && (self.0 > 0 || self.1 == other.1)
    }
}

/// Contents of `update.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    /// Update without being asked, at most once a day.
    auto: bool,
    /// Version to stay on.
    pin: Option<String>,
    /// When the last automatic check started.
    checked_at: i64,
}

/// The directory that the installer made.
#[derive(Debug)]
struct Install {
    dir: PathBuf,
}

impl Install {
    /// Returns `None` for a copy that the installer did not make.
    fn find() -> Result<Option<Self>> {
        let exe = std::env::current_exe().context("the path of this program is unknown")?;
        // A link to the program can be anywhere. On Windows, resolving adds a `\\?\` prefix.
        let exe = if cfg!(windows) {
            exe
        } else {
            fs::canonicalize(exe)?
        };
        let dir = exe.parent().context("this program has no directory")?;
        Ok(dir.join(SETTINGS_FILE).is_file().then(|| Self {
            dir: dir.to_path_buf(),
        }))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }

    fn current(&self) -> PathBuf {
        self.file("workctl")
    }

    fn previous(&self) -> PathBuf {
        self.file("workctl-previous")
    }

    fn incoming(&self) -> PathBuf {
        self.file("workctl-new")
    }

    fn settings(&self) -> Result<Settings> {
        let path = self.dir.join(SETTINGS_FILE);
        let text = fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("{} is damaged", path.display()))
    }

    fn save(&self, settings: &Settings) -> Result<()> {
        let path = self.dir.join(SETTINGS_FILE);
        let temp = self.dir.join("update.json.tmp");
        fs::write(&temp, serde_json::to_string_pretty(settings)?)
            .and_then(|()| fs::rename(&temp, &path))
            .with_context(|| format!("failed to write {}", path.display()))
    }

    /// One update at a time. The operating system releases the lock if the process dies.
    fn lock(&self) -> Result<File> {
        let path = self.dir.join("update.lock");
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => bail!("another update is running"),
            Err(TryLockError::Error(error)) => Err(error).context("failed to lock update.lock"),
        }
    }

    /// Puts `workctl-new` in place and keeps the current binary as `workctl-previous`.
    // @spec WCTL-UPD-002
    fn swap(&self) -> Result<()> {
        let (current, previous) = (self.current(), self.previous());
        self.discard(&previous)?;
        if cfg!(windows) {
            // A running program can be renamed on Windows, but not replaced.
            fs::rename(&current, &previous).context("failed to set the current version aside")?;
            if let Err(error) = fs::rename(self.incoming(), &current) {
                fs::rename(&previous, &current)
                    .context("failed to put the current version back")?;
                return Err(error).context("failed to install the new version");
            }
        } else {
            fs::hard_link(&current, &previous)
                .context("failed to set the current version aside")?;
            fs::rename(self.incoming(), &current).context("failed to install the new version")?;
        }
        Ok(())
    }

    /// Removes a binary. One that is still running on Windows is moved aside and removed later.
    fn discard(&self, path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) if cfg!(windows) => {
                let aside = self.file(&format!(
                    "workctl-old-{}-{}",
                    now_epoch_secs()?,
                    std::process::id()
                ));
                fs::rename(path, aside)
                    .with_context(|| format!("failed to replace {}", path.display()))
            }
            Err(error) => {
                Err(error).with_context(|| format!("failed to replace {}", path.display()))
            }
        }
    }

    /// Removes what earlier updates had to leave because it was running.
    fn sweep(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("workctl-old-")
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Version and checksum of the binary for this system in one release.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Offer {
    version: Version,
    asset: String,
    sha256: String,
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

fn sha256_of(path: &Path) -> Result<String> {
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

/// Runs a program without a terminal and stops it after `limit`. Returns its output, or why it
/// failed. Output goes through files in `dir`, so a full pipe cannot block it.
fn run_limited(dir: &Path, mut program: Command, limit: Duration) -> Result<String> {
    let (out, err) = (dir.join("update.out"), dir.join("update.err"));
    let mut child = program
        .stdin(Stdio::null())
        .stdout(File::create(&out)?)
        .stderr(File::create(&err)?)
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let read =
        |path: &Path| fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
    let (printed, complaint) = (read(&out)?, read(&err)?);
    let _ = fs::remove_file(&out);
    let _ = fs::remove_file(&err);
    match status {
        Some(status) if status.success() => Ok(printed),
        Some(_) => bail!("{}", complaint.lines().next().unwrap_or("it failed")),
        None => bail!("no answer within {} seconds", limit.as_secs()),
    }
}

/// Downloads one file of a release, or of the latest one, into the install directory.
///
/// `curl` needs no account. While the repository is private only the GitHub CLI can read it, with
/// the login the user already has.
// @spec WCTL-UPD-001
fn download(
    install: &Install,
    release: Option<Version>,
    asset: &str,
    to: &Path,
    limit: Duration,
) -> Result<()> {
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
    let mut curl = command::at(Some(&install.dir), "curl");
    curl.args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", protocols, "--proto-redir", "=https"])
        .args(["--connect-timeout", "5", "--output"])
        .arg(to)
        .arg(format!("{}/{place}/{asset}", base.trim_end_matches('/')));
    let Err(first) = run_limited(&install.dir, curl, limit) else {
        return Ok(());
    };
    if mirror.is_some() {
        bail!("{asset} could not be downloaded: {first:#}");
    }
    let mut gh = command::at(Some(&install.dir), "gh");
    gh.args(["release", "download"]);
    if let Some(version) = release {
        gh.arg(format!("v{version}"));
    }
    gh.args(["--repo", &format!("github.com/{REPOSITORY}")])
        .args(["--pattern", asset, "--clobber", "--output"])
        .arg(to)
        .env("GH_PROMPT_DISABLED", "1");
    match run_limited(&install.dir, gh, limit) {
        Ok(_) => Ok(()),
        Err(second) => bail!(
            "{asset} could not be downloaded, with curl ({first:#}) or with the GitHub CLI ({second:#})"
        ),
    }
}

fn look_up(install: &Install, release: Option<Version>) -> Result<Offer> {
    let path = install.dir.join("update.sums");
    let fetched = download(install, release, CHECKSUMS, &path, CHECK_LIMIT)
        .and_then(|()| Ok(fs::read_to_string(&path)?));
    let _ = fs::remove_file(&path);
    let offer = find_offer(&fetched?)?;
    if let Some(wanted) = release {
        ensure!(
            offer.version == wanted,
            "the release v{wanted} contains version {}",
            offer.version
        );
    }
    Ok(offer)
}

/// Starts a binary and returns the version it names.
fn version_of(install: &Install, path: &Path) -> Result<Version> {
    let mut program = command::at(Some(&install.dir), &path.to_string_lossy());
    program.arg("--version");
    let printed = run_limited(&install.dir, program, START_LIMIT)?;
    printed
        .strip_prefix("workctl ")
        .and_then(|version| version.parse().ok())
        .with_context(|| format!("it calls itself `{printed}`"))
}

/// Downloads, checks and installs one version. A failure leaves the current one in place.
// @spec WCTL-UPD-001, WCTL-UPD-002
fn apply(install: &Install, offer: &Offer) -> Result<()> {
    let incoming = install.incoming();
    let result = (|| {
        download(
            install,
            Some(offer.version),
            &offer.asset,
            &incoming,
            DOWNLOAD_LIMIT,
        )?;
        let found = sha256_of(&incoming)?;
        ensure!(
            found == offer.sha256,
            "{} does not match its checksum: expected {}, found {found}",
            offer.asset,
            offer.sha256
        );
        make_executable(&incoming)?;
        let started = version_of(install, &incoming).context("the new version does not start")?;
        ensure!(
            started == offer.version,
            "the binary for {} calls itself {started}",
            offer.version
        );
        install.swap()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&incoming);
    }
    result.context("nothing was changed")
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

/// Runs `workctl update`.
// @spec WCTL-UPD-001, WCTL-UPD-002, WCTL-UPD-003
pub fn run(args: &UpdateArgs) -> Result<()> {
    let install = Install::find()?.context(
        "this copy of workctl was not made by the installer, so it does not update itself; update it the way you installed it",
    )?;
    if args.check {
        return check(&install);
    }
    let _lock = install.lock()?;
    install.sweep();
    let mut settings = install.settings()?;
    if let Some(switch) = args.auto {
        settings.auto = switch == Switch::On;
        install.save(&settings)?;
        let state = if settings.auto { "on" } else { "off" };
        say!("Automatic updates are {state}")?;
        if let (true, Some(pin)) = (settings.auto, &settings.pin) {
            say!("They stay idle while workctl is pinned to {pin}")?;
        }
        return Ok(());
    }
    if args.unpin {
        settings.pin = None;
        install.save(&settings)?;
        say!("No longer pinned. Run `workctl update` to get the latest version")?;
        return Ok(());
    }
    if args.rollback {
        return roll_back(&install, settings);
    }
    if let Some(wanted) = args.to {
        let offer = look_up(&install, Some(wanted))?;
        if version_of(&install, &install.current()).ok() != Some(wanted) {
            apply(&install, &offer)?;
        }
        settings.pin = Some(wanted.to_string());
        install.save(&settings)?;
        say!("workctl is now {wanted}, and stays there until `workctl update --unpin`")?;
        return Ok(());
    }
    if let Some(pin) = &settings.pin {
        bail!("workctl is pinned to {pin}; run `workctl update --unpin` first");
    }
    let running = Version::running()?;
    let offer = look_up(&install, None)?;
    if offer.version <= running {
        say!("workctl {running} is up to date")?;
        return Ok(());
    }
    apply(&install, &offer)?;
    say!(
        "Updated workctl from {running} to {}. `workctl update --rollback` goes back",
        offer.version
    )?;
    Ok(())
}

fn check(install: &Install) -> Result<()> {
    let settings = install.settings()?;
    let running = Version::running()?;
    let latest = look_up(install, None)?.version;
    say!("installed  {running}")?;
    say!("latest     {latest}")?;
    say!("pinned     {}", settings.pin.as_deref().unwrap_or("no"))?;
    say!("automatic  {}", if settings.auto { "on" } else { "off" })?;
    Ok(())
}

// @spec WCTL-UPD-002, WCTL-UPD-003
fn roll_back(install: &Install, mut settings: Settings) -> Result<()> {
    let previous = install.previous();
    ensure!(
        previous.is_file(),
        "there is no previous version to go back to"
    );
    let version = version_of(install, &previous).context("the previous version does not start")?;
    // Copied, because `swap` sets the current version aside under the same name.
    fs::copy(&previous, install.incoming()).context("failed to copy the previous version")?;
    install.swap()?;
    settings.pin = Some(version.to_string());
    install.save(&settings)?;
    say!("workctl is back to {version}, and stays there until `workctl update --unpin`")?;
    Ok(())
}

/// Updates between tasks if the user turned that on. It never fails the command it follows.
// @spec WCTL-UPD-004
pub fn run_automatic() {
    match try_automatic() {
        Ok(None) => {}
        Ok(Some(note)) => complain!("{note}"),
        Err(error) => complain!("note: the automatic update did not happen: {error:#}"),
    }
}

fn try_automatic() -> Result<Option<String>> {
    let Some(install) = Install::find()? else {
        return Ok(None);
    };
    let idle = |settings: &Settings, now: i64| {
        !settings.auto
            || settings.pin.is_some()
            || (0..AUTOMATIC_INTERVAL_SECS).contains(&(now - settings.checked_at))
    };
    let now = now_epoch_secs()?;
    if idle(&install.settings()?, now) {
        return Ok(None);
    }
    let Ok(_lock) = install.lock() else {
        return Ok(None);
    };
    // Another process may have finished an update while this one waited to start.
    let mut settings = install.settings()?;
    if idle(&settings, now) {
        return Ok(None);
    }
    settings.checked_at = now;
    install.save(&settings)?;
    install.sweep();

    let running = Version::running()?;
    let offer = look_up(&install, None)?;
    if offer.version <= running {
        return Ok(None);
    }
    if !offer.version.same_series(running) {
        return Ok(Some(format!(
            "note: workctl {} is available. It may change the ledger or commands, so it is not installed automatically; read its release notes, then run `workctl update`",
            offer.version
        )));
    }
    apply(&install, &offer)?;
    Ok(Some(format!(
        "note: workctl was updated from {running} to {}. `workctl update --rollback` goes back",
        offer.version
    )))
}

#[cfg(test)]
mod tests {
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
}
