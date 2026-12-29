//! The format of `workctl.toml`: its settings, their limits and the defaults of each profile.
//!
//! Everything here is pure. [`crate::rules`] decides which copy of the file is parsed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scope::{HOTSPOT_PATTERNS, fold_case, matches_glob};

/// Tracked configuration file at the repository root.
pub const CONFIG_FILE: &str = "workctl.toml";
/// Target branch of a repository whose operator has not chosen one.
pub const DEFAULT_TARGET: &str = "main";

const SCHEMA_VERSION: i64 = 1;
const DEFAULT_WORKTREE_PATH: &str = "../wt-{id}";
const DEFAULT_LEASE_MINUTES: i64 = 30;
const MAX_LEASE_MINUTES: i64 = 24 * 60;
/// Build output that the `rust` profile can always produce again.
const RUST_DISPOSABLE: &[&str] = &["target/**"];
const ID_PLACEHOLDER: &str = "{id}";

/// Named set of defaults and built-in behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// `just check`, `just test`, spec checks, the original protected files and Cargo isolation.
    Rust,
    /// Assumes no toolchain.
    Generic,
}

impl Profile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Generic => "generic",
        }
    }
}

/// Commands that verification must run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checks {
    /// `just check` and `just test`, supplied by workctl itself.
    BuiltIn,
    /// Commands supplied by the repository, each a program with its arguments.
    Repository(Vec<Vec<String>>),
    /// Nothing is configured, so nothing can be verified.
    Missing,
}

impl Checks {
    /// Lists the commands for display and audit.
    #[must_use]
    pub fn commands(&self) -> Vec<Vec<String>> {
        match self {
            Self::BuiltIn => ["check", "test"]
                .map(|recipe| vec!["just".to_owned(), recipe.to_owned()])
                .to_vec(),
            Self::Repository(commands) => commands.clone(),
            Self::Missing => Vec::new(),
        }
    }
}

/// Settings that stay with a claim until the next one.
// @spec WCTL-CFG-006
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimRules {
    pub lease_secs: i64,
    pub protected_files: Vec<String>,
}

impl ClaimRules {
    /// Rules of a claim that was made before rules were stored.
    #[must_use]
    pub fn builtin() -> Self {
        Config::builtin().claim_rules()
    }

    /// Returns `true` if only a task with `allow_hotspot` may change `path`.
    ///
    /// Letter case is ignored: `Package.json` replaces `package.json` in a checkout on Windows and
    /// macOS. Apart from that, the path is taken literally.
    // @spec WCTL-HOTSPOT-001, WCTL-CFG-007, WCTL-SCOPE-005
    #[must_use]
    pub fn protects(&self, path: &str) -> bool {
        let path = fold_case(path);
        path == CONFIG_FILE
            || self
                .protected_files
                .iter()
                .any(|glob| matches_glob(&fold_case(glob), &path))
    }
}

/// Validated settings with every default filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub profile: Profile,
    pub target_branch: Option<String>,
    pub worktree_path: String,
    pub lease_minutes: i64,
    pub protected_files: Vec<String>,
    pub checks: Checks,
    pub spec_check: bool,
    /// Whether an agent who held a task may review it.
    // @spec WCTL-CFG-011
    pub self_review: bool,
    /// Ignored files that cleanup may delete and that a review does not mention.
    // @spec WCTL-CFG-012
    pub disposable_files: Vec<String>,
    /// Settings that the file named, as opposed to defaults.
    named: BTreeSet<&'static str>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(rename = "schema_version")]
    _schema_version: i64,
    profile: Profile,
    target_branch: Option<String>,
    worktree_path: Option<String>,
    lease_minutes: Option<i64>,
    protected_files: Option<Vec<String>>,
    checks: Option<Vec<Vec<String>>>,
    spec_check: Option<bool>,
    self_review: Option<bool>,
    disposable_files: Option<Vec<String>>,
}

impl Config {
    /// Behavior of a repository without a configuration file.
    // @spec WCTL-CFG-001
    #[must_use]
    pub fn builtin() -> Self {
        Self::defaults(Profile::Rust)
    }

    fn defaults(profile: Profile) -> Self {
        let rust = profile == Profile::Rust;
        let protected: &[&str] = if rust { HOTSPOT_PATTERNS } else { &[] };
        let disposable: &[&str] = if rust { RUST_DISPOSABLE } else { &[] };
        let owned = |globs: &[&str]| globs.iter().map(|glob| (*glob).to_owned()).collect();
        Self {
            profile,
            target_branch: None,
            worktree_path: DEFAULT_WORKTREE_PATH.to_owned(),
            lease_minutes: DEFAULT_LEASE_MINUTES,
            protected_files: owned(protected),
            checks: if rust {
                Checks::BuiltIn
            } else {
                Checks::Missing
            },
            spec_check: rust,
            self_review: true,
            disposable_files: owned(disposable),
            named: BTreeSet::new(),
        }
    }

    /// Parses and validates a configuration file. Errors are one printable line.
    // @spec WCTL-CFG-001, WCTL-CFG-002
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(bytes).map_err(|_| "it is not valid UTF-8".to_owned())?;
        // A newer format may contain anything, so its version is judged before its keys.
        let table: toml::Table = toml::from_str(text).map_err(|error| describe(&error, text))?;
        match table.get("schema_version") {
            None => return Err(format!("`schema_version = {SCHEMA_VERSION}` is required")),
            Some(toml::Value::Integer(SCHEMA_VERSION)) => {}
            Some(toml::Value::Integer(other)) => {
                return Err(format!(
                    "schema_version {other} is not supported; this version of workctl reads {SCHEMA_VERSION}"
                ));
            }
            Some(_) => {
                return Err(format!(
                    "schema_version must be the number {SCHEMA_VERSION}"
                ));
            }
        }
        let raw: RawConfig = toml::from_str(text).map_err(|error| describe(&error, text))?;
        Self::validate(raw)
    }

    fn validate(raw: RawConfig) -> Result<Self, String> {
        let mut config = Self::defaults(raw.profile);
        if let Some(branch) = raw.target_branch {
            check_branch_name(&branch).map_err(|why| format!("target_branch {why}"))?;
            config.target_branch = Some(branch);
            config.named.insert("target_branch");
        }
        if let Some(template) = raw.worktree_path {
            check_worktree_path(&template).map_err(|why| format!("worktree_path {why}"))?;
            config.worktree_path = template;
            config.named.insert("worktree_path");
        }
        if let Some(minutes) = raw.lease_minutes {
            if !(1..=MAX_LEASE_MINUTES).contains(&minutes) {
                return Err(format!(
                    "lease_minutes must be between 1 and {MAX_LEASE_MINUTES}, not {minutes}"
                ));
            }
            config.lease_minutes = minutes;
            config.named.insert("lease_minutes");
        }
        if let Some(globs) = raw.protected_files {
            check_globs("protected_files", &globs)?;
            config.protected_files = globs;
            config.named.insert("protected_files");
        }
        if let Some(commands) = raw.checks {
            if commands.is_empty() {
                return Err("checks must list at least one command; leave it out to use the profile's default".to_owned());
            }
            for (at, command) in commands.iter().enumerate() {
                check_command(command)
                    .map_err(|why| format!("checks: command {} {why}", at + 1))?;
            }
            config.checks = Checks::Repository(commands);
            config.named.insert("checks");
        }
        if let Some(enabled) = raw.spec_check {
            if enabled && raw.profile != Profile::Rust {
                return Err(format!(
                    "spec_check reads Rust sources and is not available in the `{}` profile",
                    raw.profile.as_str()
                ));
            }
            config.spec_check = enabled;
            config.named.insert("spec_check");
        }
        if let Some(allowed) = raw.self_review {
            config.self_review = allowed;
            config.named.insert("self_review");
        }
        if let Some(globs) = raw.disposable_files {
            check_globs("disposable_files", &globs)?;
            config.disposable_files = globs;
            config.named.insert("disposable_files");
        }
        Ok(config)
    }

    /// Names where a setting came from: the file, or the default of its profile.
    #[must_use]
    pub fn source(&self, setting: &str) -> &'static str {
        if self.named.contains(setting) {
            "file"
        } else {
            "profile"
        }
    }

    /// Settings that a claim made now keeps.
    #[must_use]
    pub fn claim_rules(&self) -> ClaimRules {
        ClaimRules {
            lease_secs: self.lease_secs(),
            protected_files: self.protected_files.clone(),
        }
    }

    #[must_use]
    pub const fn lease_secs(&self) -> i64 {
        self.lease_minutes * 60
    }

    /// Resolves the checkout of a task against the primary checkout, without touching the disk.
    // @spec WCTL-CFG-005
    #[must_use]
    pub fn checkout_path(&self, primary: &Path, slug: &str) -> Option<PathBuf> {
        let mut path = primary.to_path_buf();
        for segment in self.worktree_path.replace(ID_PLACEHOLDER, slug).split('/') {
            if segment != ".." {
                path.push(segment);
            } else if !path.pop() {
                return None;
            }
        }
        Some(with_plain_slashes(path))
    }
}

/// Git prints `/` on Windows too, and `Path::push` adds `\`. A path with both is easy to misread
/// in a shell. Verbatim paths (`\\?\`) are valid only with `\`.
fn with_plain_slashes(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(text) if cfg!(windows) && !text.starts_with(r"\\?\") => {
            PathBuf::from(text.replace('\\', "/"))
        }
        _ => path,
    }
}

/// Turns a TOML error into one line that starts with its position.
fn describe(error: &toml::de::Error, text: &str) -> String {
    let mut message = printable(&error.message().replace('\n', ", "));
    if message == "duplicate key"
        && let Some(key) = error.span().and_then(|span| text.get(span))
    {
        message = format!("duplicate key `{}`", printable(key));
    }
    // The span of a missing key covers the whole file and would point at the wrong line.
    let start = error
        .span()
        .map(|span| span.start)
        .filter(|_| !message.starts_with("missing field"));
    match start.and_then(|start| text.get(..start)) {
        Some(before) => format!("line {}: {message}", before.matches('\n').count() + 1),
        None => message,
    }
}

/// Escapes characters that could move the cursor, hide text or reorder it on a terminal.
#[must_use]
pub fn printable(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let plain = matches!(c, '\'' | '"' | '\\');
            let mut shown = String::new();
            if plain {
                shown.push(c);
            } else {
                shown.extend(c.escape_debug());
            }
            shown.chars().collect::<Vec<_>>()
        })
        .collect()
}

/// Shows a command so that every argument boundary and unusual character is visible.
// @spec WCTL-TRUST-002
#[must_use]
pub fn show_command(command: &[String]) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:@+,".contains(c);
    command
        .iter()
        .map(|argument| {
            if !argument.is_empty() && argument.chars().all(plain) {
                argument.clone()
            } else {
                format!("{argument:?}")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Applies the rules of `git check-ref-format` and keeps targets apart from task branches.
// @spec WCTL-CFG-004
pub fn check_branch_name(name: &str) -> Result<(), String> {
    let quoted = format!("{name:?}");
    if name
        .get(..5)
        .is_some_and(|start| start.eq_ignore_ascii_case("task/"))
    {
        return Err(format!(
            "{quoted} is a task branch; work is published to the target, never from it"
        ));
    }
    let odd = |c: char| c.is_control() || " ~^:?*[\\".contains(c);
    let bad_part = |part: &str| {
        let extension = part.rsplit_once('.').map(|(_, extension)| extension);
        part.is_empty()
            || part.starts_with('.')
            || part.ends_with('.')
            || extension.is_some_and(|name| name.eq_ignore_ascii_case("lock"))
    };
    let refused = name == "HEAD"
        || name == "@"
        || name.starts_with('-')
        || name.starts_with("refs/")
        || name.contains("..")
        || name.contains("@{")
        || name.contains(odd)
        || name.split('/').any(bad_part);
    if refused {
        return Err(format!("{quoted} is not a usable local branch name"));
    }
    Ok(())
}

// @spec WCTL-CFG-005
fn check_worktree_path(template: &str) -> Result<(), String> {
    let quoted = format!("{template:?}");
    if template.contains('\\') {
        return Err(format!("{quoted} must use forward slashes"));
    }
    if template.starts_with('/') || template.contains(':') {
        return Err(format!(
            "{quoted} must be relative to the primary checkout, such as \"{DEFAULT_WORKTREE_PATH}\""
        ));
    }
    if template.contains(|c: char| c.is_control() || "*?\"<>|".contains(c)) {
        return Err(format!(
            "{quoted} contains a character that some systems do not allow in a path"
        ));
    }
    let last = template.rsplit('/').next().unwrap_or_default();
    let rest = template.replacen(ID_PLACEHOLDER, "", 1);
    if !last.contains(ID_PLACEHOLDER) || rest.contains(['{', '}']) {
        return Err(format!(
            "{quoted} must contain {ID_PLACEHOLDER} exactly once, in its last part"
        ));
    }
    let mut inside = false;
    for segment in template.split('/') {
        if segment == ".." && !inside {
            continue;
        }
        inside = true;
        if segment == ".." {
            return Err(format!("{quoted} may use `..` only at the start"));
        }
        if segment.eq_ignore_ascii_case(".git") {
            return Err(format!("{quoted} points into the Git directory"));
        }
        if segment.is_empty() || segment.ends_with(['.', ' ']) || segment.starts_with(' ') {
            return Err(format!("{quoted} has an unusable part {segment:?}"));
        }
    }
    Ok(())
}

fn check_globs(setting: &str, globs: &[String]) -> Result<(), String> {
    globs.iter().try_for_each(|glob| {
        check_glob(glob).map_err(|why| format!("{setting} entry {glob:?} {why}"))
    })
}

// @spec WCTL-CFG-007, WCTL-CFG-012
fn check_glob(glob: &str) -> Result<(), String> {
    if glob.trim().is_empty() {
        return Err("is empty".to_owned());
    }
    if glob.trim() != glob || glob.contains(char::is_control) {
        return Err("has surrounding spaces or control characters".to_owned());
    }
    if glob.contains('\\') || glob.starts_with('/') || glob.split('/').any(|part| part == "..") {
        return Err("must be relative to the repository root, with forward slashes".to_owned());
    }
    if glob.ends_with('/') {
        return Err(format!(
            "names a directory; write \"{glob}**\" to name its files"
        ));
    }
    if glob.starts_with('!') || glob.contains(['{', '}']) {
        return Err("uses unsupported syntax; `*`, `?` and `**` are available".to_owned());
    }
    Ok(())
}

// @spec WCTL-CHECK-001
fn check_command(command: &[String]) -> Result<(), String> {
    let Some(program) = command.first().filter(|program| !program.trim().is_empty()) else {
        return Err("has no program".to_owned());
    };
    if command.iter().any(|argument| argument.contains('\0')) {
        return Err("contains a NUL character".to_owned());
    }
    let parts = program.split('/').collect::<Vec<_>>();
    let escapes = program.contains(['\\', ':'])
        || (parts.len() > 1 && parts.iter().any(|part| part.is_empty() || *part == ".."))
        || matches!(program.as_str(), "." | "..");
    if escapes {
        return Err(format!(
            "starts {program:?}; use a program name from PATH, or a path inside the checkout with forward slashes"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(line: &str) -> Result<Config, String> {
        Config::parse(format!("schema_version = 1\nprofile = \"generic\"\n{line}\n").as_bytes())
    }

    // @spec WCTL-CFG-001
    #[test]
    fn omitted_settings_take_the_default_of_the_named_profile() -> Result<(), String> {
        let rust = Config::parse(b"schema_version = 1\nprofile = \"rust\"\n")?;
        assert_eq!(rust, Config::builtin());
        assert_eq!(rust.lease_secs(), 1800);
        assert_eq!(
            rust.checks.commands(),
            [["just", "check"], ["just", "test"]]
        );
        let generic = with("")?;
        assert_eq!(generic.checks, Checks::Missing);
        assert!(generic.protected_files.is_empty() && !generic.spec_check);
        assert_eq!(generic.worktree_path, rust.worktree_path);
        assert_eq!(generic.source("lease_minutes"), "profile");
        assert_eq!(with("lease_minutes = 30")?.source("lease_minutes"), "file");
        Ok(())
    }

    // @spec WCTL-CFG-002
    #[test]
    fn errors_stay_on_one_printable_line() {
        let hostile = "schema_version = 1\nprofile = \"generic\"\n\"\\u001b[2J\\nfake\" = 1\n";
        let error = Config::parse(hostile.as_bytes()).err().unwrap_or_default();
        assert!(error.starts_with("line 3: unknown field"), "{error}");
        assert!(!error.contains(char::is_control), "{error}");
        let error = with("lease_minutes = ").err().unwrap_or_default();
        assert!(
            error.starts_with("line 3") && !error.contains('\n'),
            "{error}"
        );
    }

    // @spec WCTL-CFG-004
    #[test]
    fn target_branches_follow_git_naming_and_are_never_task_branches() {
        for good in ["main", "develop", "release/2.x", "feature/task/1", "é"] {
            assert_eq!(check_branch_name(good), Ok(()), "{good}");
        }
        for bad in [
            "",
            "-x",
            "HEAD",
            "@",
            "a..b",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "a//b",
            "/a",
            "a/",
            ".a",
            "a.lock",
            "a.",
            "a@{1}",
            "refs/heads/a",
            "task/a",
            "TASK/a",
            "a\nb",
            "a*",
            "a\\b",
        ] {
            assert!(check_branch_name(bad).is_err(), "{bad}");
        }
    }

    // @spec WCTL-CFG-005
    #[test]
    fn checkout_locations_resolve_against_the_primary_checkout() -> Result<(), String> {
        let primary = Path::new("/work/shop");
        let place = |template: &str| {
            with(&format!("worktree_path = {template:?}"))
                .map(|config| config.checkout_path(primary, "t-1"))
        };
        assert_eq!(place("../wt-{id}")?, Some("/work/wt-t-1".into()));
        assert_eq!(place("../../trees/{id}")?, Some("/trees/t-1".into()));
        assert_eq!(place(".trees/{id}")?, Some("/work/shop/.trees/t-1".into()));
        assert_eq!(place("../../../../{id}")?, None);
        for bad in [
            "",
            "wt",
            "{id}/wt",
            "{id}{id}",
            "{id}/{id}",
            "/{id}",
            "a/../{id}",
            "./{id}",
            "a//{id}",
            ".GIT/{id}",
            "{id}.",
            "{id} ",
            "{name}-{id}",
            "a*{id}",
            "C:/{id}",
        ] {
            assert!(place(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    // @spec WCTL-CFG-007
    #[test]
    fn the_configuration_file_is_protected_even_by_an_empty_list() -> Result<(), String> {
        let rules = with("protected_files = []")?.claim_rules();
        assert!(rules.protects(CONFIG_FILE));
        assert!(!rules.protects("Cargo.toml"));
        let rules = with("protected_files = [\"infra/**\", \"*.lock\"]")?.claim_rules();
        assert!(rules.protects("infra/a/b.tf") && rules.protects("yarn.lock"));
        assert!(!rules.protects("web/yarn.lock"));
        // The spelling does not matter, neither in the path nor in the setting (WCTL-SCOPE-005).
        for path in ["WorkCtl.TOML", "Infra/A", "YARN.LOCK"] {
            assert!(rules.protects(path), "{path}");
        }
        for path in [" workctl.toml", "workctl.toml ", "a/workctl.toml"] {
            assert!(!rules.protects(path), "{path}");
        }
        let rules = with("protected_files = [\"Infra/Größe.*\"]")?.claim_rules();
        assert!(rules.protects("infra/GRÖßE.tf"));
        for bad in ["infra/", "!a", "*.{js,ts}", "/a", "a/../b", " a", "a\\b"] {
            assert!(with(&format!("protected_files = [{bad:?}]")).is_err());
        }
        Ok(())
    }

    // @spec WCTL-CFG-011, WCTL-CFG-012
    #[test]
    fn review_and_cleanup_settings_have_defaults_and_limits() -> Result<(), String> {
        let rust = Config::builtin();
        assert!(rust.self_review);
        assert_eq!(rust.disposable_files, ["target/**"]);
        let generic = with("")?;
        assert!(generic.self_review && generic.disposable_files.is_empty());
        assert_eq!(generic.source("self_review"), "profile");

        let set = with("self_review = false\ndisposable_files = [\"node_modules/**\"]")?;
        assert!(!set.self_review);
        assert_eq!(set.disposable_files, ["node_modules/**"]);
        assert_eq!(set.source("self_review"), "file");
        assert_eq!(set.source("disposable_files"), "file");
        assert!(with("self_review = \"no\"").is_err());
        for bad in ["dist/", "../cache/**", "/tmp/**", ""] {
            assert!(with(&format!("disposable_files = [{bad:?}]")).is_err());
        }
        Ok(())
    }

    // @spec WCTL-CHECK-001
    #[test]
    fn check_programs_are_names_or_paths_inside_the_checkout() {
        for good in ["npm", "scripts/lint", "./lint.sh"] {
            assert!(with(&format!("checks = [[{good:?}]]")).is_ok(), "{good}");
        }
        for bad in [
            "",
            " ",
            "/bin/sh",
            "../x",
            "a/../../x",
            "C:x",
            "a\\b",
            "..",
            "a/",
        ] {
            assert!(with(&format!("checks = [[{bad:?}]]")).is_err(), "{bad}");
        }
        assert!(with("checks = [[\"a\", \"\\u0000\"]]").is_err());
    }

    // @spec WCTL-TRUST-002
    #[test]
    fn commands_are_shown_without_ambiguity() {
        let shown = |parts: &[&str]| {
            show_command(&parts.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(shown(&["npm", "run", "lint"]), "npm run lint");
        assert_eq!(shown(&["npm", "run lint", ""]), "npm \"run lint\" \"\"");
        assert_eq!(
            shown(&["a", "\u{1b}[2J\u{202e}"]),
            "a \"\\u{1b}[2J\\u{202e}\""
        );
    }
}
