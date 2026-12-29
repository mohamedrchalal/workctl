//! Path normalization, exact glob matching, glob overlap detection, and Hotspot classification.

use std::collections::BTreeSet;

use anyhow::{Result, bail, ensure};

use crate::config::{ClaimRules, printable};
use crate::db::TaskRecord;

/// Protected files of the built-in `rust` profile, which require `allow_hotspot = true`.
pub const HOTSPOT_PATTERNS: &[&str] = &[
    "docs/high-level-design.md",
    "docs/arrows/index.yaml",
    "contracts/**",
    "crates/contracts/**",
    "Cargo.toml",
    "Cargo.lock",
    "clippy.toml",
    "deny.toml",
    "AGENTS.md",
    "CLAUDE.md",
];

/// What a scope may look like, for messages that refuse one.
const SCOPE_FORM: &str = "Name files relative to the repository root, such as `src/**` or `docs/*.md`; `**` alone is the whole repository";

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathToken<'a> {
    DoubleStar,
    Segment(&'a str),
}

/// Normalizes a path or glob to forward-slash relative POSIX form.
#[must_use]
pub fn normalize_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let mut parts = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        parts.push(seg);
    }
    parts.join("/")
}

/// Splits a comma-separated list into trimmed non-empty strings.
#[must_use]
pub fn parse_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Splits a comma-separated scope list into normalized glob strings.
#[must_use]
pub fn parse_scope_csv(raw: &str) -> Vec<String> {
    parse_csv(raw).iter().map(|glob| read_scope(glob)).collect()
}

/// Normalizes one scope. A directory (`docs/`, or `.` for the repository) stands for its files.
/// Without `**` it would match none of them, and work inside it would not count as overlapping.
fn read_scope(typed: &str) -> String {
    let path = normalize_path(typed);
    let names_directory = matches!(typed.trim().rsplit(['/', '\\']).next(), Some("" | "."));
    if !names_directory || path == "**" || path.ends_with("/**") {
        path
    } else if path.is_empty() {
        "**".to_owned()
    } else {
        format!("{path}/**")
    }
}

/// Returns `true` if `path` matches at least one glob in `scopes`. The path is taken literally, as
/// Git reports it (see [`matches_glob`]).
// @spec WCTL-SCOPE-002
#[must_use]
pub fn is_in_scope(path: &str, scopes: &[String]) -> bool {
    scopes.iter().any(|scope| matches_glob(scope, path))
}

/// Reads the scopes given to `add`. The text is checked as it was typed, because normalizing it
/// hides a leading slash.
// @spec WCTL-SCOPE-004
pub fn read_scopes(id: &str, raw: &str) -> Result<Vec<String>> {
    check_scopes(id, &parse_csv(raw))?;
    Ok(parse_scope_csv(raw))
}

/// Refuses the scope of a new task if it cannot be used.
// @spec WCTL-SCOPE-004
pub fn check_scopes(id: &str, scopes: &[String]) -> Result<()> {
    ensure!(
        !scopes.is_empty(),
        "task `{id}` must declare at least one scope glob. {SCOPE_FORM}"
    );
    for scope in scopes {
        if let Some(problem) = scope_problem(scope) {
            bail!(
                "task `{id}` cannot have the scope `{}`: it {problem}. {SCOPE_FORM}",
                printable(scope)
            );
        }
    }
    Ok(())
}

/// Says why a scope cannot belong to a new task. Such a scope either matches no path that Git
/// reports, so that every write is refused later, or hides an overlap with another task.
// @spec WCTL-SCOPE-004
fn scope_problem(scope: &str) -> Option<&'static str> {
    if scope.trim_start().starts_with(['/', '\\']) {
        return Some("starts with a slash and is not relative to the repository");
    }
    let path = normalize_path(scope);
    let has_part = |test: fn(&str) -> bool| path.split('/').any(test);
    if matches!(path.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic()) {
        Some("starts with a drive and is not relative to the repository")
    } else if has_part(|part| part == "..") {
        Some("contains `..`; write the path that it leads to")
    } else if has_part(|part| part.eq_ignore_ascii_case(".git")) {
        Some("points into a `.git` directory, whose files are never part of a commit")
    } else if path.contains(['{', '}']) {
        // Without this, `src/{a,b}/**` would become the scopes `src/{a` and `b}/**`.
        Some(
            "contains a brace, and a scope has no alternatives; list the paths separately, such as `src/a/**,src/b/**`, and write `?` for a brace in a file name",
        )
    } else {
        None
    }
}

/// A changed path that a task may not deliver. `verify-write` and the review report the same ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    /// The file is protected and the task has no `--hotspot`.
    Protected(String),
    /// No scope glob of the task matches the path.
    OutOfScope(String),
}

impl Violation {
    /// Describes the violation in one line.
    #[must_use]
    pub fn describe(&self, task: &TaskRecord) -> String {
        match self {
            Self::Protected(file) => format!(
                "hotspot file `{file}` blocked (task `{}` does not have allow_hotspot)",
                task.id
            ),
            Self::OutOfScope(file) => format!(
                "out-of-scope file `{file}` (allowed: {})",
                task.scope_paths.join(", ")
            ),
        }
    }
}

/// Compares changed paths with a task's scope and the protected files of `rules`, in the order of
/// `files`. One path can violate both.
// @spec WCTL-SCOPE-002, WCTL-HOTSPOT-001
#[must_use]
pub fn violations(task: &TaskRecord, rules: &ClaimRules, files: &[String]) -> Vec<Violation> {
    let mut found = Vec::new();
    for file in files {
        if rules.protects(file) && !task.allow_hotspot {
            found.push(Violation::Protected(file.clone()));
        }
        if !is_in_scope(file, &task.scope_paths) {
            found.push(Violation::OutOfScope(file.clone()));
        }
    }
    found
}

/// Lists violations for a message, each on a line of its own.
#[must_use]
pub fn list_violations(task: &TaskRecord, found: &[Violation]) -> String {
    let lines: Vec<String> = found.iter().map(|one| one.describe(task)).collect();
    format!("\n  - {}", lines.join("\n  - "))
}

/// Returns all deduplicated pairs `(left_glob, right_glob)` whose matched path sets intersect,
/// ordered deterministically. The pairs keep the spelling that the tasks declared.
// @spec WCTL-SCOPE-001, WCTL-READY-002
#[must_use]
pub fn find_all_scope_overlaps(left: &[String], right: &[String]) -> Vec<(String, String)> {
    let right: Vec<_> = right.iter().map(|glob| (glob, comparable(glob))).collect();
    let mut overlaps = BTreeSet::new();
    for l in left {
        let wanted = comparable(l);
        for (r, held) in &right {
            if comparable_overlap(wanted.as_deref(), held.as_deref()) {
                overlaps.insert((l.clone(), (*r).clone()));
            }
        }
    }
    overlaps.into_iter().collect()
}

/// Maps a character so that spellings which differ only in letter case become equal.
///
/// Going through upper case joins letters with several lower-case forms, such as `σ` and `ς`. A
/// character always stays one character, so `ß` is not `ss`: file systems do the same, and `?` in a
/// glob stands for exactly one.
fn fold_char(c: char) -> char {
    fn single(mut mapped: impl Iterator<Item = char>, otherwise: char) -> char {
        match (mapped.next(), mapped.next()) {
            (Some(one), None) => one,
            _ => otherwise,
        }
    }
    let upper = single(c.to_uppercase(), c);
    single(upper.to_lowercase(), upper)
}

/// Folds letter case and changes nothing else, so a folded path is still literal.
// @spec WCTL-SCOPE-005
#[must_use]
pub fn fold_case(text: &str) -> String {
    // Almost every path is ASCII, where this is far cheaper than looking up each character.
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.chars().map(fold_char).collect()
}

/// Brings a scope into the form in which scopes are compared with each other, or returns `None` if
/// it leaves the repository.
// @spec WCTL-SCOPE-005, WCTL-SCOPE-006
fn comparable(glob: &str) -> Option<String> {
    resolve_parents(&normalize_path(glob)).map(|path| fold_case(&path))
}

/// Resolves the `..` segments of a normalized glob. Returns `None` if they lead out of the
/// repository. Only tasks from before WCTL-SCOPE-004 have any.
///
/// `**` stands for any number of folders, also none, so `..` after it has several readings. The
/// result covers all of them that stay in the repository, and sometimes more. Work that needlessly
/// waits is better than an overlap that nobody sees.
// @spec WCTL-SCOPE-006
fn resolve_parents(path: &str) -> Option<String> {
    if !path.split('/').any(|part| part == "..") {
        return Some(path.to_owned());
    }
    // Never has two `**` in a row. They mean the same as one, and the step back from `**` relies on
    // a name before it.
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        let after_any = parts.last() == Some(&"**");
        match part {
            // `x/a/**/..` is `x`, where `**` stands for nothing, or anything in `x/a`. Without `a`,
            // `x/**` covers both. If `x` ends with `**`, that is the one to keep.
            ".." if after_any => {
                parts.pop();
                parts.pop();
                if parts.last() != Some(&"**") {
                    parts.push("**");
                }
            }
            ".." => {
                parts.pop()?;
            }
            "**" if after_any => {}
            _ => parts.push(part),
        }
    }
    // What `..` leads to is a folder, and a folder stands for its files.
    let leads_to_folder = path.rsplit('/').next() == Some("..");
    if leads_to_folder && parts.last() != Some(&"**") {
        parts.push("**");
    }
    Some(parts.join("/"))
}

/// Returns `true` if `path` matches `pattern` (`**`, `*`, `?`, literal segments).
///
/// Only the pattern is normalized, because a person typed it. ` docs/a` is not in `docs`, and outside
/// Windows `docs\a` is one file name, so changing the path would accept files from elsewhere.
// @spec WCTL-SCOPE-002
#[must_use]
pub fn matches_glob(pattern: &str, path: &str) -> bool {
    let norm_pat = normalize_path(pattern);
    let pat_tokens = tokenize(&norm_pat);
    let path_segs: Vec<&str> = if path.is_empty() {
        Vec::new()
    } else {
        path.split('/').collect()
    };
    let mut memo = Memo::new(pat_tokens.len(), path_segs.len());
    match_tokens(&pat_tokens, &path_segs, 0, 0, &mut memo)
}

/// Returns `true` if there exists at least one path matching both globs, which come from
/// [`comparable`]. Nobody can say what a scope outside the repository covers, so it overlaps with
/// every other.
// @spec WCTL-SCOPE-001, WCTL-SCOPE-006
fn comparable_overlap(left: Option<&str>, right: Option<&str>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return true;
    };
    let left_tokens = tokenize(left);
    let right_tokens = tokenize(right);
    let mut memo = Memo::new(left_tokens.len(), right_tokens.len());
    tokens_overlap(&left_tokens, &right_tokens, 0, 0, &mut memo)
}

/// Results that a comparison has already found, for each pair of positions in its two sides. One
/// table is much cheaper to create than a list of rows.
struct Memo {
    width: usize,
    results: Vec<Option<bool>>,
}

impl Memo {
    /// Makes room for the positions of both sides, including the end of each.
    fn new(left: usize, right: usize) -> Self {
        let width = right + 1;
        Self {
            width,
            results: vec![None; (left + 1) * width],
        }
    }

    fn at(&mut self, i: usize, j: usize) -> &mut Option<bool> {
        &mut self.results[i * self.width + j]
    }
}

fn tokenize(norm: &str) -> Vec<PathToken<'_>> {
    if norm.is_empty() {
        return Vec::new();
    }
    norm.split('/')
        .map(|seg| {
            if seg == "**" {
                PathToken::DoubleStar
            } else {
                PathToken::Segment(seg)
            }
        })
        .collect()
}

fn match_tokens(pat: &[PathToken<'_>], segs: &[&str], i: usize, j: usize, memo: &mut Memo) -> bool {
    if let Some(cached) = *memo.at(i, j) {
        return cached;
    }
    let result = match (pat.get(i), segs.get(j)) {
        (None, None) => true,
        (Some(PathToken::DoubleStar), _) => {
            match_tokens(pat, segs, i + 1, j, memo)
                || (j < segs.len() && match_tokens(pat, segs, i, j + 1, memo))
        }
        (Some(PathToken::Segment(seg_pat)), Some(seg)) => {
            segment_matches(seg_pat, seg) && match_tokens(pat, segs, i + 1, j + 1, memo)
        }
        _ => false,
    };
    *memo.at(i, j) = Some(result);
    result
}

fn tokens_overlap(
    left: &[PathToken<'_>],
    right: &[PathToken<'_>],
    i: usize,
    j: usize,
    memo: &mut Memo,
) -> bool {
    if let Some(cached) = *memo.at(i, j) {
        return cached;
    }
    let result = match (left.get(i), right.get(j)) {
        (None, None) => true,
        (Some(PathToken::DoubleStar), _) => {
            tokens_overlap(left, right, i + 1, j, memo)
                || (j < right.len() && tokens_overlap(left, right, i, j + 1, memo))
        }
        (_, Some(PathToken::DoubleStar)) => {
            tokens_overlap(left, right, i, j + 1, memo)
                || (i < left.len() && tokens_overlap(left, right, i + 1, j, memo))
        }
        (Some(PathToken::Segment(a)), Some(PathToken::Segment(b))) => {
            segments_overlap(a, b) && tokens_overlap(left, right, i + 1, j + 1, memo)
        }
        _ => false,
    };
    *memo.at(i, j) = Some(result);
    result
}

/// Tells whether a segment stands for more than itself. The others can be
/// compared directly, which saves most of the work in a long glob.
fn has_wildcard(segment: &str) -> bool {
    segment.contains(['*', '?'])
}

fn segment_matches(pattern: &str, text: &str) -> bool {
    if !has_wildcard(pattern) {
        return pattern == text;
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut memo = Memo::new(p.len(), t.len());
    match_chars(&p, &t, 0, 0, &mut memo)
}

fn match_chars(p: &[char], t: &[char], i: usize, j: usize, memo: &mut Memo) -> bool {
    if let Some(cached) = *memo.at(i, j) {
        return cached;
    }
    let result = match (p.get(i), t.get(j)) {
        (None, None) => true,
        (Some('*'), _) => {
            match_chars(p, t, i + 1, j, memo) || (j < t.len() && match_chars(p, t, i, j + 1, memo))
        }
        (Some('?'), Some(_)) => match_chars(p, t, i + 1, j + 1, memo),
        (Some(pc), Some(tc)) if pc == tc => match_chars(p, t, i + 1, j + 1, memo),
        _ => false,
    };
    *memo.at(i, j) = Some(result);
    result
}

fn segments_overlap(left: &str, right: &str) -> bool {
    if !has_wildcard(left) && !has_wildcard(right) {
        return left == right;
    }
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let mut memo = Memo::new(a.len(), b.len());
    chars_overlap(&a, &b, 0, 0, &mut memo)
}

fn chars_overlap(a: &[char], b: &[char], i: usize, j: usize, memo: &mut Memo) -> bool {
    if let Some(cached) = *memo.at(i, j) {
        return cached;
    }
    let result = match (a.get(i), b.get(j)) {
        (None, None) => true,
        (Some('*'), _) => {
            chars_overlap(a, b, i + 1, j, memo)
                || (j < b.len() && chars_overlap(a, b, i, j + 1, memo))
        }
        (_, Some('*')) => {
            chars_overlap(a, b, i, j + 1, memo)
                || (i < a.len() && chars_overlap(a, b, i + 1, j, memo))
        }
        (Some('?'), Some(_)) | (Some(_), Some('?')) => chars_overlap(a, b, i + 1, j + 1, memo),
        (Some(ac), Some(bc)) if ac == bc => chars_overlap(a, b, i + 1, j + 1, memo),
        _ => false,
    };
    *memo.at(i, j) = Some(result);
    result
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;

    fn globs_overlap(left: &str, right: &str) -> bool {
        comparable_overlap(comparable(left).as_deref(), comparable(right).as_deref())
    }

    // @spec WCTL-SCOPE-001
    #[test]
    fn disjoint_segment_scopes_do_not_overlap() {
        let research = parse_scope_csv("docs/intent/research/**,crates/research/**");
        let canon = parse_scope_csv("docs/intent/canon/**,crates/canon/**");
        assert_eq!(find_all_scope_overlaps(&research, &canon), Vec::new());
    }

    // @spec WCTL-SCOPE-001
    #[test]
    fn parent_and_child_globs_overlap() {
        assert!(globs_overlap("docs/**", "docs/intent/research/**"));
        assert!(globs_overlap(
            "crates/contracts/**",
            "crates/contracts/src/lib.rs"
        ));
        assert!(globs_overlap(
            "crates/*/src/lib.rs",
            "crates/canon/src/*.rs"
        ));
        assert!(!globs_overlap(
            "crates/*/src/lib.rs",
            "crates/canon/src/*.toml"
        ));
    }

    // @spec WCTL-SCOPE-001
    #[test]
    fn normalizes_windows_separators_for_overlap() {
        assert!(globs_overlap(r"crates\canon\**", "crates/canon/src/lib.rs"));
        assert!(matches_glob(
            r".\crates\canon\**",
            "crates/canon/src/lib.rs"
        ));
    }

    // @spec WCTL-SCOPE-005
    #[test]
    fn overlap_ignores_letter_case_beyond_ascii() {
        for (left, right) in [
            ("SRC/Lib.rs", "src/**"),
            ("docs/ÄÖÜ-é.md", "Docs/äöü-É.MD"),
            ("ПЛАН/*", "план/x"),
            ("ΟΔΟΣ/a", "οδος/A"),
            ("ΟΔΟΣ/a", "οδοσ/a"),
            ("stra?e/a", "STRAẞE/a"),
            ("straße/a", "STRAẞE/a"),
            ("İ?/a", "İx/a"),
        ] {
            assert!(globs_overlap(left, right), "{left} {right}");
            assert!(globs_overlap(right, left), "{right} {left}");
        }
        for (left, right) in [("straße/a", "STRASSE/a"), ("é", "E"), ("Src/a", "src/B")] {
            assert!(!globs_overlap(left, right), "{left} {right}");
        }
        // A task's own scope still needs the exact spelling.
        assert!(!matches_glob("src/**", "Src/a"));
        assert!(!matches_glob("ä", "Ä"));
    }

    // @spec WCTL-SCOPE-006
    #[test]
    fn parent_segments_of_old_scopes_are_resolved() {
        let resolved = |glob: &str| comparable(glob);
        for (glob, expected) in [
            ("src/../Docs/**", Some("docs/**")),
            (r"a\b\..\..\c", Some("c")),
            ("a/*/../b", Some("a/b")),
            ("a..b/..c/x..", Some("a..b/..c/x..")),
            // `**` may stand for no segment at all, so the result covers both readings.
            ("a/b/**/../c", Some("a/**/c")),
            ("a/**/**/../../c", Some("**/c")),
            // The second `..` leads out of `b`, if every `**` stands for nothing.
            ("a/b/**/c/**/../../d", Some("a/**/d")),
            ("a/b/..", Some("a/**")),
            ("a/b/**/..", Some("a/**")),
            ("src/..", Some("**")),
            ("..", None),
            ("a/../../b", None),
            ("../a/b", None),
        ] {
            assert_eq!(resolved(glob).as_deref(), expected, "{glob}");
        }
        assert!(globs_overlap("a/b/**/../c", "a/c"));
        assert!(globs_overlap("a/b/**/../c", "a/b/x/c"));
        for other in ["docs/**", "x", "../elsewhere"] {
            assert!(globs_overlap("../a", other) && globs_overlap(other, "../a"));
        }
    }

    /// The folders that a glob with `..` can stand for, as a person would work them out: `**` is
    /// replaced by every row of names, and each `..` then takes away the name before it. A reading
    /// that leaves the repository is dropped. Names are `a` and `b`, and `**` makes no row longer
    /// than `DEPTH`.
    fn readings(parts: &[&str]) -> BTreeSet<Vec<&'static str>> {
        const DEPTH: usize = 4;
        let longer = |row: &Vec<&'static str>, part: &str| -> Vec<Vec<&'static str>> {
            ["a", "b"]
                .into_iter()
                .filter(|name| matches!(part, "*" | "**") || *name == part)
                .map(|name| [&row[..], &[name]].concat())
                .collect()
        };
        let mut rows = BTreeSet::from([Vec::new()]);
        // What `..` leads to is a folder, and a folder stands for its files.
        let files = (parts.last() == Some(&"..")).then_some(&"**");
        for part in parts.iter().chain(files) {
            let mut next = BTreeSet::new();
            let mut open: Vec<_> = rows.into_iter().collect();
            while let Some(mut row) = open.pop() {
                match *part {
                    ".." => {
                        if row.pop().is_some() {
                            next.insert(row);
                        }
                    }
                    "**" => {
                        if row.len() < DEPTH {
                            open.extend(longer(&row, part));
                        }
                        next.insert(row);
                    }
                    _ => next.extend(longer(&row, part)),
                }
            }
            rows = next;
        }
        rows
    }

    /// Compares one glob with [`readings`]. Returns how many paths it had to cover.
    fn covers_every_reading(parts: &[&str]) -> usize {
        let glob = parts.join("/");
        let rows = readings(parts);
        // With `**`, a reading that is too long for this can still stay in the repository.
        if rows.is_empty() && !parts.contains(&"**") {
            assert_eq!(comparable(&glob), None, "{glob}");
        }
        let paths = rows.iter().filter(|row| !row.is_empty());
        for path in paths.clone().map(|row| row.join("/")) {
            assert!(
                globs_overlap(&glob, &path),
                "{glob} is compared as {:?}, which misses {path}",
                comparable(&glob)
            );
        }
        paths.count()
    }

    // @spec WCTL-SCOPE-006
    #[test]
    fn a_resolved_scope_covers_every_reading_of_the_old_one() {
        let mut compared = 0;
        // Every glob of up to seven parts, for everything that depends on their order.
        let mut globs: Vec<Vec<&str>> = vec![Vec::new()];
        for _ in 0..7 {
            globs = globs
                .iter()
                .flat_map(|glob| ["a", "**", ".."].map(|part| [&glob[..], &[part]].concat()))
                .collect();
            compared += globs
                .iter()
                .map(|glob| covers_every_reading(glob))
                .sum::<usize>();
        }
        // Longer ones with every kind of part. The numbers are the same in each run.
        let mut state = 1_u32;
        let mut random = |below: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) % below
        };
        for _ in 0..2000 {
            let glob: Vec<&str> = (0..8 + random(4))
                .map(|_| match random(8) {
                    0 | 1 => "a",
                    2 => "b",
                    3 => "*",
                    4 | 5 => "**",
                    _ => "..",
                })
                .collect();
            compared += covers_every_reading(&glob);
        }
        assert!(compared > 10_000, "only {compared} paths were compared");
    }

    // @spec WCTL-SCOPE-002
    #[test]
    fn scope_membership_blocks_out_of_scope_paths() {
        let scopes = parse_scope_csv("docs/intent/judge/**,crates/judge/**");
        assert!(is_in_scope("crates/judge/src/lib.rs", &scopes));
        assert!(is_in_scope("docs/intent/judge/judge-specs.md", &scopes));
        assert!(!is_in_scope("crates/writer/src/lib.rs", &scopes));
        assert!(!is_in_scope("Cargo.toml", &scopes));
    }

    // @spec WCTL-SCOPE-002, WCTL-INT-005
    #[test]
    fn changed_paths_are_compared_as_git_reports_them() -> Result<()> {
        let conn = rusqlite::Connection::open_in_memory()?;
        crate::db::init_schema(&conn)?;
        let scopes = serde_json::to_string(&parse_scope_csv(r" .\docs\**, notes.txt"))?;
        conn.execute(
            "INSERT INTO tasks
             (id, segment, title, state, scope_paths, depends_on, created_at, updated_at)
             VALUES ('T-1', 's', 't', 'claimed', ?1, '[]', 1, 1)",
            [scopes],
        )?;
        let task = crate::db::fetch_task(&conn, "T-1")?.context("the task was just added")?;
        let rules = ClaimRules::builtin();
        let of = |path: &str| violations(&task, &rules, &[path.to_owned()]);
        for inside in [
            "docs/a",
            "docs/ a b ",
            "docs/a\nb",
            r"docs/a\b",
            "notes.txt",
        ] {
            assert_eq!(of(inside), Vec::new(), "{inside:?}");
        }
        // Each is another file than the one it resembles, and none of them is protected.
        for outside in [
            " docs/a",
            "docs /a",
            r"docs\a",
            "./docs/a",
            " notes.txt",
            "notes.txt ",
            "notes.txt\n",
            " Cargo.toml",
        ] {
            let expected = vec![Violation::OutOfScope(outside.to_owned())];
            assert_eq!(of(outside), expected, "{outside:?}");
        }
        let both = vec![
            Violation::Protected("Cargo.toml".to_owned()),
            Violation::OutOfScope("Cargo.toml".to_owned()),
        ];
        assert_eq!(of("Cargo.toml"), both);
        Ok(())
    }

    // @spec WCTL-HOTSPOT-001
    #[test]
    fn hotspot_matcher_identifies_protected_paths() {
        let rules = crate::config::ClaimRules::builtin();
        let is_hotspot = |path: &str| rules.protects(path);
        assert!(is_hotspot("docs/high-level-design.md"));
        assert!(is_hotspot("docs/arrows/index.yaml"));
        assert!(is_hotspot("contracts/rubrics/narrative_antipatterns.yaml"));
        assert!(is_hotspot("crates/contracts/src/lib.rs"));
        assert!(is_hotspot("Cargo.toml"));
        assert!(is_hotspot("Cargo.lock"));
        assert!(is_hotspot("clippy.toml"));
        assert!(is_hotspot("deny.toml"));
        assert!(is_hotspot("AGENTS.md"));
        assert!(is_hotspot("CLAUDE.md"));
        assert!(is_hotspot("claude.MD"));
        assert!(is_hotspot("Contracts/Rubrics/a.yaml"));
        assert!(!is_hotspot("crates/canon/src/lib.rs"));
        assert!(!is_hotspot("docs/intent/canon/canon-specs.md"));
    }
}
