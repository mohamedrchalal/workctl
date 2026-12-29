//! Static verifier ensuring every `// @spec <ID>` in `crates/**/*.rs` resolves to `docs/intent/**/*-specs.md`.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Result, bail, ensure};

use crate::config::{CONFIG_FILE, Profile};
use crate::db::open_db_readonly;
use crate::git::{collect_files_with_suffix, git_common_dir, read_text_file, repo_root};
use crate::output::say;
use crate::rules::load_with_note;

/// Runs the repository-wide `@spec` linkage check and returns the number of verified annotations.
// @spec WCTL-SPEC-001
fn run_spec_check(repo_root: &Path) -> Result<usize> {
    let defined = load_defined_specs(repo_root)?;
    let crates_dir = repo_root.join("crates");
    let rust_files = collect_files_with_suffix(&crates_dir, ".rs")?;

    let mut verified_count = 0_usize;
    let mut errors = Vec::new();

    for file in rust_files {
        let content = read_text_file(&file)?;
        for (idx, line) in content.lines().enumerate() {
            for spec_id in extract_spec_annotations(line) {
                if defined.contains(&spec_id) {
                    verified_count += 1;
                } else {
                    let rel = file.strip_prefix(repo_root).unwrap_or(&file);
                    errors.push(format!(
                        "{}:{}: unresolved @spec `{spec_id}`",
                        rel.display(),
                        idx + 1
                    ));
                }
            }
        }
    }

    if !errors.is_empty() {
        bail!(
            "spec-check failed with {} unresolved annotation(s):\n  - {}",
            errors.len(),
            errors.join("\n  - ")
        );
    }
    Ok(verified_count)
}

fn load_defined_specs(repo_root: &Path) -> Result<BTreeSet<String>> {
    let intent_dir = repo_root.join("docs").join("intent");
    let spec_files = collect_files_with_suffix(&intent_dir, "-specs.md")?;
    let mut ids = BTreeSet::new();
    for file in spec_files {
        let content = read_text_file(&file)?;
        for id in extract_defined_spec_ids(&content) {
            ids.insert(id);
        }
    }
    Ok(ids)
}

/// Extracts spec IDs from a `// @spec ID1, ID2` standalone comment line.
#[must_use]
pub fn extract_spec_annotations(line: &str) -> Vec<String> {
    let trimmed = line.trim_start();
    let Some(rest) = trimmed.strip_prefix("// @spec") else {
        return Vec::new();
    };
    if let Some(first) = rest.chars().next()
        && !first.is_whitespace()
    {
        return Vec::new();
    }
    rest.split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';')
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Extracts all semantic EARS spec IDs (e.g., `CAN-LEDGER-001`, `WCTL-SCOPE-001`) from markdown text.
#[must_use]
pub fn extract_defined_spec_ids(markdown: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for raw_token in markdown.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-')) {
        if is_valid_spec_id(raw_token) {
            ids.insert(raw_token.to_owned());
        }
    }
    ids
}

fn is_valid_spec_id(token: &str) -> bool {
    let parts: Vec<&str> = token.split('-').collect();
    if parts.len() < 3 {
        return false;
    }
    let Some(last) = parts.last() else {
        return false;
    };
    let last_is_digits = (2..=4).contains(&last.len()) && last.bytes().all(|b| b.is_ascii_digit());
    if !last_is_digits {
        return false;
    }
    parts[..parts.len() - 1].iter().all(|seg| {
        !seg.is_empty()
            && seg
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && seg.bytes().any(|b| b.is_ascii_uppercase())
    })
}

/// Runs `workctl spec-check`.
// @spec WCTL-SPEC-001, WCTL-CFG-010
pub fn run() -> Result<()> {
    let root = repo_root()?;
    let conn = open_db_readonly(&git_common_dir()?)?;
    let config = load_with_note(conn.as_ref(), &root)?.config;
    if config.profile == Profile::Generic {
        bail!(
            "spec-check reads Rust sources; the `generic` profile in `{CONFIG_FILE}` does not include it"
        );
    }
    ensure!(
        config.spec_check,
        "spec-check is turned off by `spec_check = false` in `{CONFIG_FILE}`"
    );
    let verified = run_spec_check(&root)?;
    say!("spec-check passed ({verified} @spec annotation(s) verified)")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // @spec WCTL-SPEC-001
    #[test]
    fn parses_defined_ids_and_code_annotations() {
        let md = "- **CAN-LEDGER-001**: Ledger tracks knowledge.\n- `JDG-IDIOTBALL-002`: No ignored facts.";
        let defined = extract_defined_spec_ids(md);
        assert!(defined.contains("CAN-LEDGER-001"));
        assert!(defined.contains("JDG-IDIOTBALL-002"));
        assert!(!defined.contains("not-a-spec-001"));

        let ann = extract_spec_annotations("    // @spec CAN-LEDGER-001, JDG-IDIOTBALL-002");
        assert_eq!(ann, vec!["CAN-LEDGER-001", "JDG-IDIOTBALL-002"]);
    }
}
