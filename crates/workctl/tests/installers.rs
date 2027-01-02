//! The installers, run against a release made of local files.
//!
//! Each run gets a home directory of its own. The Windows installer runs as a copy in which the
//! names that lead to the registry are replaced by classes that use a folder with a few files. So
//! the real `PATH` and profile stay out of reach even if the script is wrong.

#[path = "support/command.rs"]
mod command;
#[path = "support/executable.rs"]
mod executable;
#[path = "support/folder.rs"]
mod folder;
#[path = "support/program.rs"]
mod program;

use std::ffi::OsString;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use folder::Folder;

const EXE: &str = std::env::consts::EXE_SUFFIX;

/// A release and one home directory for each installation.
struct Bench {
    root: Folder,
}

fn shown(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

impl Bench {
    /// Publishes `program` as the only binary of `version`.
    fn new(version: &str, system: &str, program: &[u8]) -> Result<Self> {
        // The path becomes part of a URL, so it has no spaces.
        let bench = Self {
            root: folder::create("workctl-installers")?,
        };
        let asset = format!("workctl-{version}-{system}");
        let hash = Sha256::digest(program)
            .iter()
            .fold(String::new(), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            });
        for place in ["latest/download", &format!("download/v{version}")] {
            let release = bench.root.join("release").join(place);
            fs::create_dir_all(&release)?;
            fs::write(release.join(&asset), program)?;
            fs::write(release.join("SHA256SUMS"), format!("{hash}  {asset}\n"))?;
        }
        Ok(bench)
    }

    fn url(&self) -> String {
        let release = self.root.join("release");
        let release = release.to_string_lossy().replace('\\', "/");
        format!("file:///{}", release.trim_start_matches('/'))
    }

    fn folder(&self, name: &str) -> Result<PathBuf> {
        let folder = self.root.join(name);
        fs::create_dir_all(&folder)?;
        Ok(folder)
    }

    /// Puts something called `file` into a new folder that a test can add to `PATH`.
    fn tools(&self, name: &str, file: &str) -> Result<PathBuf> {
        let folder = self.folder(name)?;
        executable::write(&folder.join(file), "#!/bin/sh\necho other\n")?;
        Ok(folder)
    }
}

fn installer(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts")
        .join(name)
}

/// The real `PATH` without the folders that contain a workctl of the person who runs the tests.
fn plain_path() -> Result<Vec<PathBuf>> {
    let path = std::env::var_os("PATH").context("PATH is not set")?;
    Ok(std::env::split_paths(&path)
        .filter(|dir| !dir.join("workctl").exists() && !dir.join(format!("workctl{EXE}")).exists())
        .collect())
}

/// `install.sh` in every shell of this machine that people run it with. A fake `uname` names the
/// system, so that the rules for macOS are tested everywhere, also with Git for Windows.
mod unix {
    use super::*;

    const VERSION: &str = "9.8.7";

    /// Folder with the shells and tools. Windows has a `bash` of its own that starts a virtual
    /// machine, so the ones of Git are named in full there.
    fn tool_folders() -> Result<Vec<PathBuf>> {
        if !cfg!(windows) {
            return Ok(vec![PathBuf::from("/bin"), PathBuf::from("/usr/bin")]);
        }
        let out = command::at(None, "git").arg("--exec-path").output()?;
        let path = PathBuf::from(String::from_utf8(out.stdout)?.trim());
        let git = path
            .ancestors()
            .nth(3)
            .context("Git for Windows has an unexpected layout")?;
        Ok(vec![git.join("usr/bin"), git.join("mingw64/bin")])
    }

    fn shell(name: &str) -> Result<Option<PathBuf>> {
        Ok(tool_folders()?
            .into_iter()
            .map(|folder| folder.join(format!("{name}{EXE}")))
            .find(|path| path.is_file()))
    }

    /// Everything that differs between two installations.
    struct Setup<'a> {
        shell: &'a Path,
        uname: &'a str,
        login: &'a str,
        home: PathBuf,
        /// Folders at the front of `PATH`.
        path: Vec<PathBuf>,
        envs: Vec<(&'a str, &'a str)>,
    }

    impl Setup<'_> {
        fn run(&self, bench: &Bench, args: &[&str]) -> Result<Output> {
            let fake = bench.folder(&format!("uname {}", self.uname))?;
            executable::write(
                &fake.join("uname"),
                format!(
                    "#!/bin/sh\ncase \"$1\" in -s) echo {} ;; *) echo x86_64 ;; esac\n",
                    self.uname
                ),
            )?;
            let path: OsString = std::env::join_paths(
                self.path
                    .iter()
                    .cloned()
                    .chain([fake])
                    .chain(tool_folders()?)
                    .chain(plain_path()?),
            )?;
            Ok(
                command::at(Some(&bench.root), &self.shell.to_string_lossy())
                    .args(args)
                    .env("PATH", path)
                    .env("HOME", &self.home)
                    .env("USERPROFILE", &self.home)
                    .env("SHELL", self.login)
                    .env("WORKCTL_RELEASE_URL", bench.url())
                    .env_remove("ZDOTDIR")
                    .env_remove("ENV")
                    .env_remove("BASH_ENV")
                    .envs(self.envs.iter().copied())
                    .output()?,
            )
        }

        fn install(&self, bench: &Bench) -> Result<String> {
            let out = self.run(bench, &[&installer("install.sh").to_string_lossy()])?;
            ensure!(out.status.success(), "{}", shown(&out));
            ensure!(out.stderr.is_empty(), "{}", shown(&out));
            Ok(String::from_utf8(out.stdout)?)
        }
    }

    fn bench(system: &str) -> Result<Bench> {
        let program = format!("#!/bin/sh\necho 'workctl {VERSION}'\n");
        Bench::new(VERSION, &format!("{system}-x86_64"), program.as_bytes())
    }

    // @spec WCTL-SETUP-007
    #[test]
    fn a_profile_that_bash_reads_is_not_hidden_on_macos() -> Result<()> {
        let bench = bench("macos")?;
        let sh = shell("sh")?.context("no sh")?;
        for (number, (present, used)) in [
            (&[".profile"][..], ".profile"),
            (&[".profile", ".bash_login"], ".bash_login"),
            (&[".profile", ".bash_profile"], ".bash_profile"),
            (&[], ".bash_profile"),
        ]
        .into_iter()
        .enumerate()
        {
            let home = bench.folder(&format!("home of ada {number}"))?;
            for name in present {
                fs::write(home.join(name), format!("export READ='{name}'\n"))?;
            }
            let setup = Setup {
                shell: &sh,
                uname: "Darwin",
                login: "/bin/bash",
                home: home.clone(),
                path: vec![],
                envs: vec![],
            };
            let shown = setup.install(&bench)?;
            ensure!(shown.contains(&format!("/{used}")), "{shown}");
            for name in [".profile", ".bash_login", ".bash_profile", ".bashrc"] {
                let text = fs::read_to_string(home.join(name)).ok();
                let expected = present.contains(&name) || name == used;
                ensure!(text.is_some() == expected, "{present:?}: {name} {text:?}");
                let changed = text.is_some_and(|text| text.contains(".workctl/bin"));
                ensure!(changed == (name == used), "{present:?}: {name}");
            }
            // Ask a login shell, which is what a terminal on macOS starts.
            let Some(bash) = shell("bash")? else { continue };
            let login = Setup {
                shell: &bash,
                ..setup
            };
            let out = login.run(&bench, &["-lc", "workctl --version; echo \"$READ\""])?;
            let answer = String::from_utf8(out.stdout)?;
            ensure!(answer.contains(&format!("workctl {VERSION}")), "{answer}");
            ensure!(present.is_empty() || answer.contains(used), "{answer}");
        }
        Ok(())
    }

    // @spec WCTL-SETUP-005
    #[test]
    fn every_other_copy_is_named_with_the_one_that_a_new_terminal_runs() -> Result<()> {
        let bench = bench("linux")?;
        let first = bench.tools("cargo copy", "workctl")?;
        let second = bench.tools("system-copy", "workctl")?;
        let mut tried = 0;
        for name in ["sh", "dash", "bash", "zsh"] {
            let Some(shell) = shell(name)? else { continue };
            tried += 1;
            let install = |home: &str, path: Vec<PathBuf>, envs: Vec<(&str, &str)>| {
                Setup {
                    shell: &shell,
                    uname: "Linux",
                    login: "/bin/bash",
                    home: bench.folder(&format!("{name} {home}"))?,
                    path,
                    envs,
                }
                .install(&bench)
            };
            let runs = |shown: &str, copy: &str| -> Result<()> {
                let line = shown
                    .lines()
                    .find(|line| line.starts_with("A new terminal will run "))
                    .with_context(|| format!("{name}: nothing about a new terminal: {shown}"))?;
                ensure!(line.contains(copy), "{name}: {line}");
                Ok(())
            };
            let others = |shown: &str| shown.matches("Another workctl is on your PATH").count();
            let ours = ".workctl/bin/workctl";

            let both = vec![first.clone(), second.clone(), first.clone()];
            let shown = install("profile", both.clone(), vec![])?;
            ensure!(others(&shown) == 2, "{name}: {shown}");
            for copy in ["cargo copy/workctl", "system-copy/workctl"] {
                ensure!(shown.contains(copy), "{name}: {shown}");
            }
            runs(&shown, ours)?;
            let profile = bench.root.join(format!("{name} profile/.bashrc"));
            ensure!(fs::read_to_string(profile)?.contains(".workctl/bin"));

            // The profile stays as it is, so the new copy is not found or not found first.
            let alone = ("WORKCTL_NO_MODIFY_PATH", "1");
            let shown = install("alone", both, vec![alone])?;
            runs(&shown, "cargo copy/workctl")?;
            ensure!(shown.contains("not the copy that was just installed"));
            ensure!(!bench.root.join(format!("{name} alone/.bashrc")).exists());
            let last = bench.root.join(format!("{name} last/.workctl/bin"));
            let shown = install("last", vec![second.clone(), last], vec![])?;
            runs(&shown, "system-copy/workctl")?;
            let front = bench.root.join(format!("{name} front/.workctl/bin"));
            let shown = install("front", vec![front, second.clone()], vec![])?;
            ensure!(others(&shown) == 1, "{name}: {shown}");
            runs(&shown, ours)?;

            let shown = install("nothing", vec![], vec![alone])?;
            ensure!(others(&shown) == 0 && shown.contains("to your PATH to use it"));
        }
        ensure!(tried > 0, "no shell was found");
        Ok(())
    }
}

/// `install.ps1` in Windows PowerShell and, where it is installed, PowerShell 7.
#[cfg(windows)]
mod windows {
    use super::*;

    const WORKCTL: &str = env!("CARGO_BIN_EXE_workctl");

    fn bench() -> Result<Bench> {
        let version = env!("CARGO_PKG_VERSION");
        Bench::new(version, "windows-x86_64.exe", &fs::read(WORKCTL)?)
    }

    /// Stands in for the registry: one file for each stored `PATH`, and a list of all changes.
    const FAKES: &str = r"
class FakeKey {
    [string]$File
    FakeKey([string]$File) { $this.File = $File }
    [object] GetValue([string]$Name, [object]$Default, [string]$Options) {
        if (-not [IO.File]::Exists($this.File)) { return $Default }
        return [IO.File]::ReadAllText($this.File)
    }
    [string[]] GetValueNames() { return @('Path') | Where-Object { [IO.File]::Exists($this.File) } }
    [string] GetValueKind([string]$Name) { return 'String' }
    [void] SetValue([string]$Name, [string]$Value, [string]$Kind) {
        [IO.File]::WriteAllText($this.File, $Value)
        [FakeRegistry]::Changed($Name + ' as ' + $Kind)
    }
    [void] Close() {}
}
class FakeHive {
    [string]$Owner
    FakeHive([string]$Owner) { $this.Owner = $Owner }
    [FakeKey] OpenSubKey([string]$Name) { return [FakeKey]::new('STORED\' + $this.Owner) }
    [FakeKey] OpenSubKey([string]$Name, [bool]$Writable) { return $this.OpenSubKey($Name) }
}
class FakeRegistry {
    static [FakeHive]$CurrentUser = [FakeHive]::new('user')
    static [FakeHive]$LocalMachine = [FakeHive]::new('machine')
    static [void] Changed([string]$What) { [IO.File]::AppendAllText('STORED\changes', $What + ';') }
    static [void] SetVariable([string]$Name, [object]$Value, [string]$Owner) {
        [FakeRegistry]::Changed('announced')
    }
}
";

    fn replace(script: &str, name: &str, other: &str) -> Result<String> {
        ensure!(
            script.contains(name),
            "`{name}` is not in the installer any more"
        );
        Ok(script.replace(name, other))
    }

    /// Copies the installer without its access to the registry. A variable that a script ignores
    /// protects nothing, and the real `PATH` belongs to the person who runs the tests.
    fn without_registry(user: &User) -> Result<PathBuf> {
        let mut script = fs::read_to_string(installer("install.ps1"))?;
        for (name, fake) in [
            ("[Microsoft.Win32.Registry]", "[FakeRegistry]"),
            (
                "[Environment]::SetEnvironmentVariable",
                "[FakeRegistry]::SetVariable",
            ),
        ] {
            script = replace(&script, name, fake)?;
        }
        if let Some(home) = &user.account {
            // The variable and the account can spell the same folder differently.
            let home = format!(r"'{}\'", home.to_string_lossy().to_ascii_uppercase());
            script = replace(
                &script,
                "[Environment]::GetFolderPath('UserProfile')",
                &home,
            )?;
        }
        script.insert_str(0, &FAKES.replace("STORED", &user.stored.to_string_lossy()));
        let lower = script.to_lowercase();
        for way in [
            "win32",
            "setenvironmentvariable",
            "hkcu",
            "hkey_",
            "setx",
            "reg.exe",
            "reg add",
            "registry::",
        ] {
            ensure!(
                !lower.contains(way),
                "`{way}` could reach the real registry"
            );
        }
        let copy = user.stored.join("install.ps1");
        fs::write(&copy, script)?;
        Ok(copy)
    }

    fn shells() -> Result<Vec<&'static str>> {
        let seven = std::env::split_paths(&std::env::var_os("PATH").context("PATH is not set")?)
            .any(|dir| dir.join("pwsh.exe").is_file());
        Ok(if seven {
            vec!["powershell.exe", "pwsh.exe"]
        } else {
            vec!["powershell.exe"]
        })
    }

    /// One user with a home directory and the stored values of both `PATH`s.
    struct User<'a> {
        bench: &'a Bench,
        shell: &'a str,
        home: PathBuf,
        /// The home directory of the account, which owns the stored `PATH`. `None` stands for the
        /// real one of the person who runs the tests.
        account: Option<PathBuf>,
        stored: PathBuf,
    }

    impl<'a> User<'a> {
        fn new(bench: &'a Bench, shell: &'a str, name: &str) -> Result<Self> {
            let home = bench.folder(&format!("{shell} {name}"))?;
            let stored = bench.folder(&format!("{shell} {name} stored"))?;
            let user = Self {
                bench,
                shell,
                account: Some(home.clone()),
                home,
                stored,
            };
            user.store("machine", r"%SystemRoot%\system32")?;
            Ok(user)
        }

        fn store(&self, owner: &str, path: &str) -> Result<()> {
            Ok(fs::write(self.stored.join(owner), path)?)
        }

        fn user_path(&self) -> Result<String> {
            Ok(fs::read_to_string(self.stored.join("user"))?)
        }

        /// Everything that was written to the registry, in order.
        fn changes(&self) -> String {
            fs::read_to_string(self.stored.join("changes")).unwrap_or_default()
        }

        fn bin(&self) -> String {
            let bin = self.home.join(r".workctl\bin");
            bin.to_string_lossy().into_owned()
        }

        fn run(&self, envs: &[(&str, &str)]) -> Result<Output> {
            self.run_copy(envs, &without_registry(self)?)
        }

        fn run_copy(&self, envs: &[(&str, &str)], copy: &Path) -> Result<Output> {
            // The documented way: the text of the script, not the file.
            let line = format!(
                "Get-Content -Raw -LiteralPath '{}' | Invoke-Expression",
                copy.display()
            );
            Ok(command::at(Some(&self.bench.root), self.shell)
                .args(["-NoProfile", "-NonInteractive", "-Command", &line])
                .env("PATH", std::env::join_paths(plain_path()?)?)
                .env("USERPROFILE", &self.home)
                .env("LOCALAPPDATA", self.home.join("local"))
                .env("APPDATA", self.home.join("roaming"))
                .env("WORKCTL_RELEASE_URL", self.bench.url())
                .envs(envs.iter().copied())
                .output()?)
        }

        fn install(&self, envs: &[(&str, &str)]) -> Result<String> {
            let out = self.run(envs)?;
            ensure!(out.status.success(), "{}: {}", self.shell, shown(&out));
            ensure!(Path::new(&self.bin()).join("workctl.exe").is_file());
            Ok(shown(&out))
        }
    }

    // @spec WCTL-UPD-014
    #[test]
    fn the_installer_looks_again_before_writing_the_pin() -> Result<()> {
        let bench = bench()?;
        for shell in shells()? {
            let user = User::new(&bench, shell, "arrived")?;
            let copy = without_registry(&user)?;
            // A copy installed by an older script while the download was in progress.
            let after_download = "$named = & $new --version";
            let arrived = format!(
                "{after_download}\n        [IO.File]::WriteAllText($target, 'arrived')\n        [IO.File]::WriteAllText((Join-Path $bin 'update.json'), 'pinned')"
            );
            fs::write(
                &copy,
                replace(&fs::read_to_string(&copy)?, after_download, &arrived)?,
            )?;
            let out = user.run_copy(&[], &copy)?;
            ensure!(
                !out.status.success() && shown(&out).contains("exists already"),
                "{}",
                shown(&out)
            );
            let bin = PathBuf::from(user.bin());
            ensure!(fs::read_to_string(bin.join("workctl.exe"))? == "arrived");
            ensure!(fs::read_to_string(bin.join("update.json"))? == "pinned");
            ensure!(user.changes().is_empty());
        }
        Ok(())
    }

    // @spec WCTL-UPD-014
    #[test]
    fn an_interrupted_install_names_only_a_repair_that_is_possible() -> Result<()> {
        let bench = bench()?;
        for shell in shells()? {
            let user = User::new(&bench, shell, "interrupted")?;
            let bin = PathBuf::from(user.bin());
            fs::create_dir_all(&bin)?;
            let settings = bin.join("update.json");
            let note =
                r#"{"pin":"0.2.0","change":{"action":"update","version":"0.3.0","sha256":"abc"}}"#;
            fs::write(&settings, note)?;
            for older in [false, true] {
                if older {
                    fs::write(bin.join("workctl-older.exe"), "saved")?;
                }
                let out = user.run(&[])?;
                let message = shown(&out);
                ensure!(
                    !out.status.success() && !message.contains("workctl-previous.exe"),
                    "{message}"
                );
                if older {
                    ensure!(
                        message.contains("workctl-older.exe") && message.contains("update --check"),
                        "{message}"
                    );
                } else {
                    ensure!(
                        message.contains("update.json")
                            && message.contains("move")
                            && !message.contains("update --check"),
                        "{message}"
                    );
                }
                ensure!(fs::read_to_string(&settings)? == note);
                ensure!(!bin.join("workctl.exe").exists() && user.changes().is_empty());
            }
        }
        Ok(())
    }

    // @spec WCTL-UPD-014
    #[test]
    fn an_installer_cannot_overwrite_an_update_between_renames() -> Result<()> {
        let bench = bench()?;
        for shell in shells()? {
            let user = User::new(&bench, shell, "swap")?;
            let bin = PathBuf::from(user.bin());
            fs::create_dir_all(&bin)?;
            let settings = bin.join("update.json");
            let note = r#"{"pin":"0.2.0","change":{"action":"rollback","version":"0.1.0","sha256":"abc"}}"#;
            fs::write(&settings, note)?;
            fs::write(bin.join("workctl-previous.exe"), "previous")?;
            let lock = fs::File::create(bin.join("update.lock"))?;
            lock.lock()?;
            let out = user.run(&[("WORKCTL_NO_MODIFY_PATH", "1")])?;
            let after = fs::read_to_string(&settings)?;
            ensure!(
                after == note,
                "installer replaced the pin and recovery note while locked: {after}"
            );
            ensure!(
                !out.status.success() && shown(&out).contains("update.lock"),
                "{}",
                shown(&out)
            );
            ensure!(!bin.join("workctl.exe").exists() && user.changes().is_empty());
            drop(lock);
            let out = user.run(&[])?;
            ensure!(
                !out.status.success() && shown(&out).contains("update --check"),
                "{}",
                shown(&out)
            );
            ensure!(fs::read_to_string(settings)? == note && !bin.join("workctl.exe").exists());
        }
        Ok(())
    }

    // @spec WCTL-SETUP-006
    #[test]
    fn the_folder_goes_to_the_front_of_the_user_path_and_the_rest_keeps_its_order() -> Result<()> {
        let bench = bench()?;
        for shell in shells()? {
            let rest = r"C:\one;%USERPROFILE%\two;C:\three;";
            let user = User::new(&bench, shell, "new")?;
            user.store("user", rest)?;
            user.install(&[])?;
            let bin = user.bin();
            ensure!(user.user_path()? == format!("{bin};{rest}"));
            let changes = user.changes();
            ensure!(changes == "Path as String;announced;", "{changes}");

            let user = User::new(&bench, shell, "back")?;
            let again = r"%USERPROFILE%\.WORKCTL\bin\";
            user.store(
                "user",
                &format!(r"C:\one;{again};%USERPROFILE%\two;C:\three"),
            )?;
            let shown = user.install(&[])?;
            let expected = format!(r"{};C:\one;%USERPROFILE%\two;C:\three", user.bin());
            ensure!(user.user_path()? == expected, "{}", user.user_path()?);
            ensure!(shown.contains("Moved"), "{shown}");

            let user = User::new(&bench, shell, "front")?;
            let already = format!(r"{again};C:\one");
            user.store("user", &already)?;
            user.install(&[])?;
            ensure!(user.user_path()? == already);
            ensure!(user.changes().is_empty(), "{}", user.changes());

            let user = User::new(&bench, shell, "empty")?;
            user.install(&[])?;
            ensure!(user.user_path()? == user.bin());
            let changes = user.changes();
            ensure!(changes == "Path as ExpandString;announced;", "{changes}");

            let user = User::new(&bench, shell, "untouched")?;
            user.store("user", rest)?;
            let shown = user.install(&[("WORKCTL_NO_MODIFY_PATH", "1")])?;
            ensure!(user.user_path()? == rest);
            ensure!(shown.contains("to your PATH to use it"), "{shown}");
            let out = user.run(&[])?;
            let refusal = self::shown(&out).replace(['\r', '\n'], "");
            ensure!(refusal.contains("exists already"), "{refusal}");
            ensure!(user.user_path()? == rest);
        }
        Ok(())
    }

    /// A substitute home directory does not change whose registry it is. This once put folders of
    /// a test into the `PATH` of a person.
    // @spec WCTL-SETUP-006
    #[test]
    fn an_installation_for_another_home_directory_leaves_the_path_of_the_account_alone()
    -> Result<()> {
        let bench = bench()?;
        for shell in shells()? {
            let other = bench.folder("home of the account")?;
            for (name, account) in [("fake", None), ("other", Some(other))] {
                let user = User {
                    account,
                    ..User::new(&bench, shell, name)?
                };
                user.store("user", r"C:\one")?;
                let shown = user.install(&[])?;
                ensure!(user.changes().is_empty(), "{}", user.changes());
                ensure!(user.user_path()? == r"C:\one");
                let advice = format!("Add {} to your PATH", user.bin());
                ensure!(shown.contains(&advice), "{shown}");
            }
        }
        Ok(())
    }

    // @spec WCTL-SETUP-005
    #[test]
    fn every_other_copy_is_named_with_the_one_that_a_new_terminal_runs() -> Result<()> {
        let bench = bench()?;
        let system = bench.tools("system copy", "workctl.exe")?;
        let cargo = bench.tools("cargo", "workctl.cmd")?;
        let (system, cargo) = (system.to_string_lossy(), cargo.to_string_lossy());
        for shell in shells()? {
            let line = |shown: &str| -> Result<String> {
                Ok(shown
                    .lines()
                    .find(|line| line.starts_with("A new terminal will run "))
                    .with_context(|| format!("nothing about a new terminal: {shown}"))?
                    .to_owned())
            };
            let user = User::new(&bench, shell, "mixed")?;
            user.store("user", &format!(r"{cargo};C:\one;{cargo}"))?;
            let shown = user.install(&[])?;
            let other = format!(r"Another workctl is on your PATH: {cargo}\workctl.cmd");
            ensure!(
                shown.to_lowercase().matches(&other.to_lowercase()).count() == 1,
                "{shown}"
            );
            ensure!(line(&shown)?.contains(&user.bin()), "{shown}");

            // The system's PATH comes before the user's, whatever the installer does.
            let user = User::new(&bench, shell, "system")?;
            user.store("machine", &format!(r"%SystemRoot%\system32;{system}"))?;
            let shown = user.install(&[])?;
            let named = line(&shown)?.to_lowercase();
            ensure!(
                named.contains(&format!(r"{system}\workctl.exe").to_lowercase()),
                "{shown}"
            );
            ensure!(
                named.contains("not the copy that was just installed"),
                "{shown}"
            );
        }
        Ok(())
    }
}
