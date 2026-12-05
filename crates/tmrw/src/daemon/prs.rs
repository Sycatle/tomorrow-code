//! The pull requests of the web (`GET /api/prs`, `MergePr`): the open pull requests of each
//! project as `gh` lists them, their checks, and the merge the person asks for.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use tmrw_web_types::{
    Check, CheckState, Delivery, DeliveryProof, DiffKind, DiffLine, FileChange, PrState,
    PullRequest, TimelineEvent,
};
use tokio::process::Command;

/// How long `gh` may take to answer.
const GH_WAIT: Duration = Duration::from_secs(20);
/// The fields of `gh pr list --json`.
const FIELDS: &str = "number,title,headRefName,author,additions,deletions,createdAt,isDraft,\
                      reviewDecision,mergeable,statusCheckRollup";

/// The open pull requests of the project `root`; none when `gh` is missing or the project has
/// no GitHub remote.
pub(super) async fn list(root: &Path) -> Vec<PullRequest> {
    let Ok(out) = gh(root, &["pr", "list", "--state", "open", "--json", FIELDS]).await else {
        return Vec::new();
    };
    let project = root.display().to_string();
    serde_json::from_str::<Vec<Value>>(&out)
        .unwrap_or_default()
        .iter()
        .filter_map(|pr| parse(pr, &project))
        .collect()
}

/// Merges the pull request `number` of `root`, its branch deleted after.
pub(super) async fn merge(root: &Path, number: u32) -> Result<(), String> {
    gh(
        root,
        &[
            "pr",
            "merge",
            &number.to_string(),
            "--merge",
            "--delete-branch",
        ],
    )
    .await
    .map(drop)
}

/// Runs again the failed jobs of the last workflow run of `branch`.
pub(super) async fn retry(root: &Path, branch: &str) -> Result<(), String> {
    let out = gh(
        root,
        &[
            "run",
            "list",
            "--branch",
            branch,
            "--limit",
            "1",
            "--json",
            "databaseId",
        ],
    )
    .await?;
    let id = serde_json::from_str::<Vec<Value>>(&out)
        .ok()
        .and_then(|runs| runs.first()?["databaseId"].as_u64())
        .ok_or_else(|| format!("no workflow run on {branch}"))?;
    gh(root, &["run", "rerun", &id.to_string(), "--failed"])
        .await
        .map(drop)
}

/// The fields of `gh pr view --json` for a delivery.
const VIEW: &str = "number,title,headRefName,additions,deletions,createdAt,mergedAt,commits,\
                    statusCheckRollup";
/// The files of a delivery with their first lines; the rest are counted only.
const FILES: usize = 20;
const LINES: usize = 40;

/// The delivery of the pull request `number` of `root`, its diff cut to the first files.
pub(super) async fn delivery(root: &Path, number: u32) -> Option<Delivery> {
    let n = number.to_string();
    let view = gh(root, &["pr", "view", &n, "--json", VIEW]).await.ok()?;
    let diff = gh(root, &["pr", "diff", &n]).await.unwrap_or_default();
    Some(parse_delivery(
        &serde_json::from_str(&view).ok()?,
        &diff,
        &root.display().to_string(),
    ))
}

fn parse_delivery(pr: &Value, diff: &str, project: &str) -> Delivery {
    let at = |value: &Value| {
        value
            .as_str()
            .and_then(|at| at.parse::<jiff::Timestamp>().ok())
            .map(jiff::Timestamp::as_second)
    };
    let created = at(&pr["createdAt"]).unwrap_or(0);
    let merged = at(&pr["mergedAt"]);
    let commits: Vec<&Value> = pr["commits"].as_array().into_iter().flatten().collect();
    let mut timeline = vec![TimelineEvent {
        at: created,
        text: "PR ouverte".to_owned(),
        key: true,
        bad: false,
    }];
    timeline.extend(commits.iter().filter_map(|commit| {
        Some(TimelineEvent {
            at: at(&commit["committedDate"])?,
            text: commit["messageHeadline"].as_str()?.to_owned(),
            key: false,
            bad: false,
        })
    }));
    if let Some(merged) = merged {
        timeline.push(TimelineEvent {
            at: merged,
            text: "Fusionnée".to_owned(),
            key: true,
            bad: false,
        });
    }
    timeline.sort_by_key(|event| event.at);
    let files = files(diff);
    let count = |key: &str| u32::try_from(pr[key].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
    Delivery {
        number: u32::try_from(pr["number"].as_u64().unwrap_or(0)).unwrap_or(0),
        title: pr["title"].as_str().unwrap_or_default().to_owned(),
        project: project.to_owned(),
        branch: pr["headRefName"].as_str().unwrap_or_default().to_owned(),
        ticket: None,
        objective: None,
        autonomy: super::web::autonomy(Path::new(project)),
        secs: 0,
        waiting_since: merged.is_none().then_some(created),
        merged: merged.is_some(),
        changes: commits
            .iter()
            .filter_map(|commit| commit["messageHeadline"].as_str().map(str::to_owned))
            .collect(),
        proofs: pr["statusCheckRollup"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| {
                let check = check(entry);
                DeliveryProof {
                    label: check.label,
                    summary: match check.state {
                        CheckState::Ok => "vert",
                        CheckState::Bad => "rouge",
                        CheckState::Running => "en cours",
                        CheckState::Todo => "en attente",
                    }
                    .to_owned(),
                    open: check.state == CheckState::Bad,
                    body: Vec::new(),
                }
            })
            .collect(),
        files_total: u32::try_from(files.len()).unwrap_or(u32::MAX),
        files: files.into_iter().take(FILES).collect(),
        added: count("additions"),
        removed: count("deletions"),
        account: String::new(),
        quota: String::new(),
        equiv_cents: 0,
        cache_pct: 0,
        subagents: 0,
        retries: 0,
        timeline,
    }
}

/// The files of a unified diff, each with its first hunk cut to [`LINES`] lines.
fn files(diff: &str) -> Vec<FileChange> {
    let mut files: Vec<FileChange> = Vec::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            let path = rest.split_once(" b/").map_or(rest, |(_, b)| b);
            files.push(FileChange {
                path: path.to_owned(),
                added: 0,
                removed: 0,
                hunk: String::new(),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if line.starts_with("@@") {
            if file.hunk.is_empty() {
                file.hunk = line.to_owned();
            }
            continue;
        }
        if file.hunk.is_empty() {
            continue;
        }
        let kind = match line.as_bytes().first() {
            Some(b'+') => {
                file.added += 1;
                DiffKind::Added
            }
            Some(b'-') => {
                file.removed += 1;
                DiffKind::Removed
            }
            Some(b' ') => DiffKind::Context,
            _ => continue,
        };
        if file.lines.len() < LINES {
            file.lines.push(DiffLine {
                kind,
                text: line[1..].to_owned(),
            });
        }
    }
    files
}

/// A pull request of `gh pr list`, as the page shows it.
fn parse(pr: &Value, project: &str) -> Option<PullRequest> {
    let checks: Vec<Check> = pr["statusCheckRollup"]
        .as_array()
        .into_iter()
        .flatten()
        .map(check)
        .collect();
    let state = if pr["isDraft"] == true {
        PrState::Draft
    } else if pr["mergeable"] == "CONFLICTING"
        || checks.iter().any(|check| check.state == CheckState::Bad)
    {
        PrState::Blocked
    } else if matches!(
        pr["reviewDecision"].as_str(),
        Some("REVIEW_REQUIRED" | "CHANGES_REQUESTED")
    ) {
        PrState::Review
    } else {
        PrState::Ready
    };
    let count = |key: &str| u32::try_from(pr[key].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
    Some(PullRequest {
        number: u32::try_from(pr["number"].as_u64()?).ok()?,
        title: pr["title"].as_str()?.to_owned(),
        project: project.to_owned(),
        branch: pr["headRefName"].as_str().unwrap_or_default().to_owned(),
        author: pr["author"]["login"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        ticket: None,
        added: count("additions"),
        removed: count("deletions"),
        created_at: pr["createdAt"]
            .as_str()
            .and_then(|at| at.parse::<jiff::Timestamp>().ok())
            .map_or(0, jiff::Timestamp::as_second),
        state,
        checks,
        session: None,
    })
}

/// A check run (`conclusion`, `status`) or a commit status (`state`).
fn check(entry: &Value) -> Check {
    let word = |key: &str| entry[key].as_str().unwrap_or_default().to_ascii_uppercase();
    let state = match (
        word("conclusion").as_str(),
        word("status").as_str(),
        word("state").as_str(),
    ) {
        ("SUCCESS" | "NEUTRAL" | "SKIPPED", _, _) | (_, _, "SUCCESS") => CheckState::Ok,
        ("FAILURE" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE", _, _)
        | (_, _, "FAILURE" | "ERROR") => CheckState::Bad,
        (_, "IN_PROGRESS" | "QUEUED" | "PENDING" | "WAITING", _) | (_, _, "PENDING") => {
            CheckState::Running
        }
        _ => CheckState::Todo,
    };
    let label = entry["name"]
        .as_str()
        .or_else(|| entry["context"].as_str())
        .unwrap_or_default()
        .to_owned();
    Check { state, label }
}

async fn gh(root: &Path, args: &[&str]) -> Result<String, String> {
    let run = Command::new("gh")
        .args(args)
        .current_dir(root)
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(GH_WAIT, run)
        .await
        .map_err(|_| "gh did not answer in time".to_owned())?
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_request_of_gh_is_blocked_by_a_red_check() {
        let pr = serde_json::json!({
            "number": 93, "title": "Router natif", "headRefName": "router",
            "author": {"login": "sycatle"}, "additions": 120, "deletions": 4,
            "createdAt": "2026-12-01T10:00:00Z", "isDraft": false,
            "reviewDecision": "", "mergeable": "MERGEABLE",
            "statusCheckRollup": [
                {"name": "test", "status": "COMPLETED", "conclusion": "FAILURE"},
                {"context": "ci/lint", "state": "SUCCESS"},
                {"name": "build", "status": "IN_PROGRESS", "conclusion": ""}
            ]
        });
        let parsed = parse(&pr, "/p").unwrap();
        assert_eq!(parsed.state, PrState::Blocked);
        let states: Vec<CheckState> = parsed.checks.iter().map(|check| check.state).collect();
        assert_eq!(
            states,
            [CheckState::Bad, CheckState::Ok, CheckState::Running]
        );
        assert_eq!(parsed.checks[1].label, "ci/lint");
        assert_eq!(parsed.created_at, 1_796_119_200);
        let draft = serde_json::json!({"number": 1, "title": "t", "isDraft": true});
        let diff = "diff --git a/src/a.rs b/src/a.rs\nindex 1..2\n--- a/src/a.rs\n+++ b/src/a.rs\n\
                    @@ -1,2 +1,2 @@\n fn a() {}\n-old\n+new\n";
        let mut view = pr.clone();
        view["commits"] = serde_json::json!([
            {"messageHeadline": "router", "committedDate": "2026-12-01T11:00:00Z"}
        ]);
        let delivery = parse_delivery(&view, diff, "/p");
        assert!(!delivery.merged);
        assert_eq!(delivery.changes, ["router"]);
        assert_eq!(delivery.files[0].path, "src/a.rs");
        assert_eq!((delivery.files[0].added, delivery.files[0].removed), (1, 1));
        assert_eq!(delivery.files[0].lines.len(), 3);
        assert!(delivery.proofs[0].open);
        assert_eq!(delivery.timeline.len(), 2);
        assert_eq!(parse(&draft, "/p").unwrap().state, PrState::Draft);
    }
}
