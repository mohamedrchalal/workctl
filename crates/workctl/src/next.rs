//! Give one pointer to someone who may have forgotten even the name of their task.

use std::fmt::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

use crate::checkout::{self, CheckoutStatus, Operation, RepoLayout};
use crate::db::{self, TaskRecord};
use crate::git::{git_common_dir, repo_root, run_git};
use crate::integration_identity::ReviewArg;
use crate::lease::IdentityArg;
use crate::output::{self, visible};
use crate::readiness::{self, format_blocker_line};
use crate::recovery::{self, duration, quote};
use crate::worktrees::ResolvedPath;
use crate::{doctor, guide, hook, tasks};

#[derive(Debug, clap::Args)]
pub struct NextArgs {
    #[command(flatten)]
    claim: IdentityArg,
    #[command(flatten)]
    review: ReviewArg,
}

// @spec WCTL-NEXT-001, WCTL-NEXT-003
pub fn run(args: &NextArgs) -> Result<()> {
    let conn = db::read_ledger()?;
    let root = repo_root()?;
    let branch = hook::checked_out_branch()?;
    let text = readiness::in_read_snapshot(&conn, || {
        let id = hook::find_task(
            &conn,
            &git_common_dir()?,
            &root,
            branch.as_deref(),
            checkout::peek_lease_file(&root),
        )?;
        let now = db::now_epoch_secs()?;
        let Some(id) = id else {
            let mut out = String::from(
                "No task in this folder. If one below is yours, go to its folder and run workctl next.\n",
            );
            for task in db::list_tasks(&conn)? {
                if matches!(task.state.as_str(), "claimed" | "in_review" | "blocked")
                    || (task.state == "ready" && task.worktree_path.is_some())
                {
                    let state = if task.state == "claimed"
                        && !readiness::is_active_task_claim(&task, now)
                    {
                        "expired"
                    } else {
                        &task.state
                    };
                    writeln!(
                        out,
                        "  {} | {} | {} | {}",
                        task.id,
                        state,
                        visible(task.agent.as_deref().unwrap_or("-")),
                        visible(task.worktree_path.as_deref().unwrap_or("-"))
                    )?;
                }
            }
            out.push_str("\nTo find new work:\n  workctl ready\n");
            return Ok(out);
        };
        let task = db::fetch_task(&conn, &id)?
            .context("the task named by the lease file is missing from the ledger")?;
        let mut out = format!("{} | {} | {}\n", id, task.state, visible(&task.title));
        let situation = match task.state.as_str() {
            "done" => Situation::Done,
            "blocked" => {
                writeln!(
                    out,
                    "  waiting: {}",
                    visible(task.summary.as_deref().unwrap_or("no reason recorded"))
                )?;
                Situation::Blocked
            }
            "ready" => return recovery::format_text(&recovery::inspect(&conn, &root, &id)?),
            "claimed" => claim(&conn, &root, &task, &args.claim, now, &mut out)?,
            "in_review" => review(&conn, &task, &args.review, now, &mut out)?,
            _ => bail!("unrecognized state for {id}"),
        };
        let agent = task.agent.as_deref().unwrap_or("");
        writeln!(out, "\n{}", advice(situation, &id, agent))?;
        Ok(out)
    })?;
    output::report(&text)
}

// @spec WCTL-NEXT-002, WCTL-NEXT-003
fn review(
    conn: &Connection,
    task: &TaskRecord,
    identity: &ReviewArg,
    now: i64,
    out: &mut String,
) -> Result<Situation> {
    let Some(lease) = readiness::find_live_review(conn, task, now)? else {
        return Ok(Situation::NeedsReview);
    };
    writeln!(
        out,
        "  reviewer: {} | {} for another {}",
        visible(&lease.agent),
        lease.phase,
        duration(lease.expires_at - now)
    )?;
    // A missing proof, including an older ledger with no review token, grants nothing.
    if !matches!(identity.check(conn, &task.id), Ok(true)) {
        return Ok(Situation::OtherReview);
    }
    // Compare the pinned commits, even when the reviewer is on another HEAD.
    let (base, candidate, target): (String, String, Option<String>) = conn.query_row(
        "SELECT base_oid,candidate_oid,target_branch FROM integration_leases WHERE task_id=?1",
        [&task.id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let target = target.as_deref().unwrap_or(crate::config::DEFAULT_TARGET);
    let tip = crate::integration_git::resolve(&format!("refs/heads/{target}"))?;
    // A verified candidate already on the target can finish an interrupted publication.
    if tip != base
        && !(lease.phase == "verified" && crate::integration_git::is_ancestor(&candidate, &tip)?)
    {
        return Ok(Situation::StaleReview(lease.agent));
    }
    anyhow::ensure!(
        crate::integration_git::is_object_id(&base)
            && crate::integration_git::is_object_id(&candidate),
        "invalid commit in review"
    );
    writeln!(
        out,
        "  Read the change first using `git diff {base}...{candidate}`."
    )?;
    Ok(Situation::Review {
        agent: lease.agent,
        phase: lease.phase,
    })
}

// @spec WCTL-NEXT-002, WCTL-NEXT-003
fn claim(
    conn: &Connection,
    root: &Path,
    task: &TaskRecord,
    identity: &IdentityArg,
    now: i64,
    out: &mut String,
) -> Result<Situation> {
    let left = task.lease_expires_at.unwrap_or(now).saturating_sub(now);
    let time = if left > 0 {
        format!("{} left", duration(left))
    } else {
        String::from("expired")
    };
    writeln!(
        out,
        "  holder: {} | {time}",
        visible(task.agent.as_deref().unwrap_or("-"))
    )?;
    if let Some(answer) = tasks::current_answer(conn, &task.id)? {
        writeln!(out, "  reopened: {}", visible(&answer))?;
    }
    if identity.claim.is_none() {
        return Ok(Situation::Missing);
    }
    if identity
        .read()
        .and_then(|i| db::check_identity(conn, task, &i))
        .is_err()
    {
        return Ok(Situation::Wrong);
    }
    let blockers = db::blockers_since_expiry(conn, task, now)?;
    for blocker in &blockers {
        writeln!(out, "  blocker: {}", format_blocker_line(blocker))?;
    }
    let layout = RepoLayout::discover(root, conn)?;
    let tree = layout.inspect_unlocked(task, &db::list_tasks(conn)?);
    let here = tree
        .expected_path
        .as_deref()
        .is_some_and(|p| ResolvedPath::of(root).is(p));
    let operation = tree.operation;
    let paused = operation.is_some_and(Operation::detaches_head)
        && checkout::paused_branch_at(root)?.as_deref() == Some(&tree.expected_branch);
    let standing = doctor::lease_file_standing(&checkout::peek_lease_file(root), task);
    writeln!(
        out,
        "  folder: {} on {}",
        visible(&layout.display(root)),
        visible(tree.observed_branch.as_deref().unwrap_or("detached HEAD"))
    )?;
    if standing != "current" {
        writeln!(out, "  lease file: {standing}")?;
    }
    if !here
        || standing != "current"
        || tree.config_problem.is_some()
        || (!tree.resumable() && !paused)
    {
        if let Some(problem) = tree.config_problem.as_ref().or(tree.problem.as_ref()) {
            writeln!(out, "  {}", visible(&problem.detail))?;
        }
        return Ok(Situation::Unsafe);
    }
    let dirty = tree.status == CheckoutStatus::Dirty;
    if dirty {
        writeln!(out, "  unfinished: {}", tree.changes.describe())?;
    }
    let rules = layout.rules()?;
    let commits = if let Some(tip) = &rules.commit {
        let count = run_git(
            Some(root),
            &["rev-list", "--count", "HEAD", "--not", tip, "--"],
        )?
        .parse::<u64>()?;
        writeln!(
            out,
            "  {} {} that {} lacks",
            count,
            if count == 1 { "commit" } else { "commits" },
            visible(&rules.target.branch)
        )?;
        count
    } else {
        0
    };
    writeln!(out, "  scope: {}", visible(&task.scope_paths.join(", ")))?;
    Ok(Situation::Mine {
        conflict: !blockers.is_empty(),
        renew: left <= 0 || left.saturating_mul(2) < db::claim_rules(conn, task)?.lease_secs,
        operation,
        dirty,
        commits,
    })
}

enum Situation {
    Done,
    Blocked,
    Missing,
    Wrong,
    Unsafe,
    Mine {
        conflict: bool,
        renew: bool,
        operation: Option<Operation>,
        dirty: bool,
        commits: u64,
    },
    NeedsReview,
    OtherReview,
    StaleReview(String),
    Review {
        agent: String,
        phase: String,
    },
}

fn name(agent: &str) -> String {
    guide::command_word(agent)
        .filter(|word| !word.is_empty() && !word.starts_with('-'))
        .map_or_else(|| quote("<AGENT>"), str::to_owned)
}

// @spec WCTL-NEXT-002
fn advice(situation: Situation, id: &str, agent: &str) -> String {
    use Situation::{Mine, Review};
    let holder = format!("{id} --agent {} --claim \"<IDENTITY>\"", name(agent));
    match situation {
        Situation::Done => "Published. Return to the project folder.\n  workctl ready".into(),
        Situation::Blocked => format!(
            "Ask the user for an answer. Change nothing here until the task is reopened with their answer.\n  workctl reopen {id} --reason \"<ANSWER>\""
        ),
        Situation::Missing => format!(
            "If that is you, set WORKCTL_CLAIM. If you no longer have it, change nothing here and wait.\n  workctl recover {id}"
        ),
        Situation::Wrong => format!(
            "Stop writing in this folder. Your identity does not match the current claim.\n  workctl recover {id}"
        ),
        Situation::Unsafe => format!(
            "Stop writing in this folder until you have checked the checkout.\n  workctl recover {id}"
        ),
        Mine { conflict: true, .. } => format!(
            "Stop writing. Wait for the conflict to clear or free the files.\n  workctl block {holder} --reason \"<REASON>\""
        ),
        Mine { renew: true, .. } => {
            format!("Renew your claim before continuing.\n  workctl heartbeat {holder}")
        }
        Mine {
            operation: Some(op),
            ..
        } => {
            let command=match op {
                Operation::Merge=>"git commit",
                Operation::Rebase=>"git rebase --continue",
                Operation::Am=>"git am --continue",
                Operation::CherryPick=>"git cherry-pick --continue",
                Operation::Revert=>"git revert --continue",
                Operation::Bisect=>return "Review the current bisect step before testing the revision.\n  git bisect log".into(),
            };
            format!(
                "Review the {op} in progress and resolve any conflicts. Aborting can discard staged work and resolutions. When ready, continue with\n  {command}"
            )
        }
        Mine { dirty: true, .. } => {
            "Stage what belongs to the task and commit it.\n  git commit".into()
        }
        Mine { commits: 0, .. } => "Start work within the scope above.".into(),
        Mine { .. } => format!(
            "If the work is complete, hand it over. Otherwise keep working.\n  workctl finish {holder} --summary \"<SUMMARY>\""
        ),
        Situation::NeedsReview => format!(
            "Another agent should claim the review.\n  workctl integrate claim {id} --agent \"<AGENT>\""
        ),
        Situation::OtherReview => {
            "If that is you, set WORKCTL_REVIEW. Otherwise wait for the reviewer to finish.".into()
        }
        Situation::StaleReview(agent) => format!(
            "The target moved. Once any checks finish, release the review and prepare a fresh candidate.\n  workctl integrate release {id} --agent {} --review \"<IDENTITY>\"",
            name(&agent)
        ),
        Review { agent, phase } => {
            let (detail, verb) = match phase.as_str() {
                "verified" => ("Publish the verified candidate.", "publish"),
                "checking" => (
                    "Wait for the checks. If interrupted, repeat verification.",
                    "verify",
                ),
                _ => ("Verify this candidate.", "verify"),
            };
            format!(
                "{detail}\n  workctl integrate {verb} {id} --agent {} --review \"<IDENTITY>\"",
                name(&agent)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // @spec WCTL-NEXT-002, WCTL-NEXT-003
    #[test]
    fn the_first_applicable_step_wins() {
        use Situation::{
            Blocked, Done, Mine, Missing, NeedsReview, OtherReview, Review, Unsafe, Wrong,
        };
        let mine = |conflict, renew, operation, dirty, commits| Mine {
            conflict,
            renew,
            operation,
            dirty,
            commits,
        };
        let review = |phase: &str| Review {
            agent: "rita".into(),
            phase: phase.into(),
        };
        let merge = Some(Operation::Merge);
        for (case, expected) in [
            (Done, "workctl ready"),
            (Blocked, "workctl reopen"),
            (Missing, "WORKCTL_CLAIM"),
            (Wrong, "Stop writing"),
            (Unsafe, "workctl recover"),
            (mine(true, true, merge, true, 1), "workctl block"),
            (mine(false, true, merge, true, 1), "workctl heartbeat"),
            (mine(false, false, merge, true, 1), "git commit"),
            (
                mine(false, false, Some(Operation::Rebase), true, 1),
                "git rebase --continue",
            ),
            (
                mine(false, false, Some(Operation::CherryPick), true, 1),
                "git cherry-pick --continue",
            ),
            (mine(false, false, None, true, 1), "git commit"),
            (mine(false, false, None, false, 1), "workctl finish"),
            (mine(false, false, None, false, 0), "Start work"),
            (NeedsReview, "integrate claim"),
            (review("claimed"), "integrate verify"),
            (review("checking"), "Wait for the checks"),
            (review("verified"), "integrate publish"),
            (OtherReview, "WORKCTL_REVIEW"),
            (Situation::StaleReview("rita".into()), "integrate release"),
        ] {
            let step = advice(case, "T-1", "untrusted;pwd");
            assert!(step.contains(expected), "{step}");
            assert!(!step.contains("untrusted;pwd"));
        }
    }
}
