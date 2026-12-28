//! What a candidate or a landed submission changed, compared with what its task may change.
//!
//! `verify-write` runs in the author's checkout and can be skipped, so the review compares again.
//! Here the paths come from commits, and nothing in a checkout can influence them.

use std::path::Path;

use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};

use crate::config::ClaimRules;
use crate::db::TaskRecord;
use crate::integration_git::{base_before_merge, changed_between, is_ancestor, merge_base};
use crate::rules::{self, Rules, Target};
use crate::scope::{Violation, violations};

/// Paths outside the scope that a reviewer accepted, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub reason: String,
    pub paths: Vec<String>,
}

impl Accepted {
    /// Audit record of the override.
    // @spec WCTL-INT-006
    pub fn evidence(&self) -> Value {
        json!({"reason": self.reason, "paths": self.paths})
    }
}

/// Reads the reason of `--allow-out-of-scope`. An empty one is refused even if nothing needs it.
// @spec WCTL-INT-006
pub fn read_reason(given: Option<&str>) -> Result<Option<&str>> {
    let reason = given.map(str::trim);
    ensure!(
        reason != Some(""),
        "--allow-out-of-scope needs a reason, which is recorded in the event history"
    );
    Ok(reason)
}

/// Everything that publication would change, with the protected files in force before it.
#[derive(Debug)]
pub struct Change {
    base: String,
    candidate: String,
    paths: Vec<String>,
    rules: ClaimRules,
}

impl Change {
    /// Compares the two pinned commits. For a merge candidate that is the result of the merge, so
    /// work that has already landed does not count.
    // @spec WCTL-INT-005
    pub fn between(root: &Path, rules: &Rules, base: &str, candidate: &str) -> Result<Self> {
        Ok(Self {
            paths: changed_between(root, base, candidate)?,
            rules: rules.config.claim_rules(),
            base: base.to_owned(),
            candidate: candidate.to_owned(),
        })
    }

    /// Reads the rules at the base as well, for a caller that has not done so.
    // @spec WCTL-INT-005
    pub fn pinned(root: &Path, target: &str, base: &str, candidate: &str) -> Result<Self> {
        Self::between(root, &rules_at(root, target, base)?, base, candidate)
    }

    /// Returns `true` if this is the change from `base` to `candidate`.
    pub fn is_between(&self, base: &str, candidate: &str) -> bool {
        self.base == base && self.candidate == candidate
    }

    /// Fails and lists every path that the task may not change. With a `reason`, paths outside the
    /// scope are accepted and returned. Protected files never are.
    // @spec WCTL-INT-005, WCTL-INT-006
    pub fn judge(&self, task: &TaskRecord, reason: Option<&str>) -> Result<Option<Accepted>> {
        let mut outside = Vec::new();
        let mut refused = Vec::new();
        for violation in violations(task, &self.rules, &self.paths) {
            match (violation, reason) {
                (Violation::OutOfScope(path), Some(_)) => outside.push(path),
                (violation, _) => refused.push(violation),
            }
        }
        refuse(task, &refused)?;
        Ok(reason
            .filter(|_| !outside.is_empty())
            .map(|reason| Accepted {
                reason: reason.to_owned(),
                paths: outside,
            }))
    }

    /// Repeats the comparison for a publication, which accepts the stored paths and no others.
    // @spec WCTL-INT-005, WCTL-INT-006
    pub fn confirm(&self, task: &TaskRecord, accepted: Option<&Accepted>) -> Result<()> {
        let refused: Vec<Violation> = violations(task, &self.rules, &self.paths)
            .into_iter()
            .filter(|violation| match violation {
                Violation::Protected(_) => true,
                Violation::OutOfScope(path) => {
                    accepted.is_none_or(|accepted| !accepted.paths.contains(path))
                }
            })
            .collect();
        refuse(task, &refused)
    }
}

fn refuse(task: &TaskRecord, found: &[Violation]) -> Result<()> {
    if found.is_empty() {
        return Ok(());
    }
    let mut advice = String::new();
    if found.iter().any(|v| matches!(v, Violation::Protected(_))) {
        advice.push_str(
            "\nNo option accepts a protected file. The task must be added with --hotspot.",
        );
    }
    if found.iter().any(|v| matches!(v, Violation::OutOfScope(_))) {
        advice.push_str(
            "\nTo accept files outside the scope, run `workctl integrate verify` with --allow-out-of-scope \"<REASON>\".",
        );
    }
    bail!(
        "the candidate changes files that `{}` may not change:{}{advice}",
        task.id,
        list(task, found)
    );
}

fn list(task: &TaskRecord, found: &[Violation]) -> String {
    let lines: Vec<String> = found.iter().map(|one| one.describe(task)).collect();
    format!("\n  - {}", lines.join("\n  - "))
}

fn rules_at(root: &Path, target: &str, commit: &str) -> Result<Rules> {
    let target = Target {
        branch: target.to_owned(),
        recorded: true,
    };
    rules::at_commit(root, target, commit.to_owned())
}

/// A submission that the target already contains.
#[derive(Debug, Clone, Copy)]
pub struct Landing<'a> {
    pub source: &'a str,
    pub target: &'a str,
    /// Commit at the tip of the target.
    pub tip: &'a str,
    /// Base of the review of this submission.
    pub reviewed: Option<&'a str>,
}

/// Result of comparing work that has already landed. Nothing can be refused any more.
#[derive(Debug)]
pub enum Landed {
    Compared {
        found: Vec<Violation>,
        /// What a person reads about `found`. Empty if there is nothing to report.
        report: String,
    },
    /// Why there was nothing to compare with.
    Unknown(String),
}

impl Landed {
    /// Compares the submission of `task` with the target as it was before the submission landed. A
    /// comparison that fails is reported and does not stop the completion.
    // @spec WCTL-INT-007
    pub fn compare(root: &Path, task: &TaskRecord, landing: Landing<'_>) -> Self {
        Self::try_compare(root, task, landing)
            .unwrap_or_else(|error| Self::Unknown(format!("{error:#}")))
    }

    fn try_compare(root: &Path, task: &TaskRecord, landing: Landing<'_>) -> Result<Self> {
        let Some(base) = landing.base(root)? else {
            bail!(
                "neither a review nor a merge commit shows the target as it was before the submission landed"
            );
        };
        // The target can have moved on since the submission left it. Those changes are not its own.
        let fork = merge_base(root, &base, landing.source)?;
        let paths = changed_between(root, &fork, landing.source)?;
        // The rules from before the landing count, because the submission can have changed them.
        let rules = rules_at(root, landing.target, &base)?.config.claim_rules();
        let found = violations(task, &rules, &paths);
        let report = if found.is_empty() {
            String::new()
        } else {
            format!(
                "warning: the submission changed files that `{}` may not change:{}",
                task.id,
                list(task, &found)
            )
        };
        Ok(Self::Compared { found, report })
    }

    /// Fields that `task_done` records.
    // @spec WCTL-INT-007
    pub fn evidence(&self) -> Value {
        let Self::Compared { found, .. } = self else {
            return json!({"scope_check": "unknown"});
        };
        let mut protected = Vec::new();
        let mut outside = Vec::new();
        for violation in found {
            match violation {
                Violation::Protected(path) => protected.push(path),
                Violation::OutOfScope(path) => outside.push(path),
            }
        }
        json!({
            "scope_check": "compared",
            "violations": {"protected": protected, "out_of_scope": outside},
        })
    }

    /// What to tell the caller, if anything.
    #[must_use]
    pub fn message(&self) -> Option<String> {
        match self {
            Self::Compared { report, .. } => Some(report.clone()).filter(|text| !text.is_empty()),
            Self::Unknown(why) => Some(format!(
                "note: the changes could not be compared with the scope of the task: {why}"
            )),
        }
    }
}

impl Landing<'_> {
    /// Finds the target as it was before the submission landed.
    // @spec WCTL-INT-007
    fn base(&self, root: &Path) -> Result<Option<String>> {
        if let Some(base) = self.reviewed
            // A review that was claimed after the merge started from a target that had the work.
            && !is_ancestor(self.source, base)?
        {
            return Ok(Some(base.to_owned()));
        }
        base_before_merge(root, self.source, self.tip)
    }
}
