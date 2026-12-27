//! Path normalization, exact glob matching, glob overlap detection, and Hotspot classification.

use std::collections::BTreeSet;

use anyhow::{Result, ensure};

use crate::config::ClaimRules;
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
    parse_csv(raw)
        .into_iter()
        .map(|glob| normalize_path(&glob))
        .filter(|glob| !glob.is_empty())
        .collect()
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
    let scopes = parse_scope_csv(raw);
    check_scopes(id, &scopes)?;
    Ok(scopes)
}

/// Refuses the scope of a new task if it cannot be used.
// @spec WCTL-SCOPE-004
pub fn check_scopes(id: &str, scopes: &[String]) -> Result<()> {
    ensure!(
        !scopes.is_empty(),
        "task `{id}` must declare at least one scope glob"
    );
    Ok(())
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

/// Returns all deduplicated pairs `(left_glob, right_glob)` whose matched path sets intersect,
/// ordered deterministically.
// @spec WCTL-SCOPE-001, WCTL-READY-002
#[must_use]
pub fn find_all_scope_overlaps(left: &[String], right: &[String]) -> Vec<(String, String)> {
    let mut overlaps = BTreeSet::new();
    for l in left {
        for r in right {
            if globs_overlap(l, r) {
                overlaps.insert((l.clone(), r.clone()));
            }
        }
    }
    overlaps.into_iter().collect()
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
    let mut memo = vec![vec![None; path_segs.len() + 1]; pat_tokens.len() + 1];
    match_tokens(&pat_tokens, &path_segs, 0, 0, &mut memo)
}

/// Returns `true` if there exists at least one path matching both `left` and `right`.
// @spec WCTL-SCOPE-001
#[must_use]
pub fn globs_overlap(left: &str, right: &str) -> bool {
    let norm_left = normalize_path(left);
    let norm_right = normalize_path(right);
    let left_tokens = tokenize(&norm_left);
    let right_tokens = tokenize(&norm_right);
    let mut memo = vec![vec![None; right_tokens.len() + 1]; left_tokens.len() + 1];
    tokens_overlap(&left_tokens, &right_tokens, 0, 0, &mut memo)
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

fn match_tokens(
    pat: &[PathToken<'_>],
    segs: &[&str],
    i: usize,
    j: usize,
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(cached) = memo[i][j] {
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
    memo[i][j] = Some(result);
    result
}

fn tokens_overlap(
    left: &[PathToken<'_>],
    right: &[PathToken<'_>],
    i: usize,
    j: usize,
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(cached) = memo[i][j] {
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
    memo[i][j] = Some(result);
    result
}

fn segment_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut memo = vec![vec![None; t.len() + 1]; p.len() + 1];
    match_chars(&p, &t, 0, 0, &mut memo)
}

fn match_chars(p: &[char], t: &[char], i: usize, j: usize, memo: &mut [Vec<Option<bool>>]) -> bool {
    if let Some(cached) = memo[i][j] {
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
    memo[i][j] = Some(result);
    result
}

fn segments_overlap(left: &str, right: &str) -> bool {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let mut memo = vec![vec![None; b.len() + 1]; a.len() + 1];
    chars_overlap(&a, &b, 0, 0, &mut memo)
}

fn chars_overlap(
    a: &[char],
    b: &[char],
    i: usize,
    j: usize,
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(cached) = memo[i][j] {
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
    memo[i][j] = Some(result);
    result
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::*;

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
        assert!(!is_hotspot("crates/canon/src/lib.rs"));
        assert!(!is_hotspot("docs/intent/canon/canon-specs.md"));
    }
}
