//! What happens on a repository, read by polling (decision D4): an open pull request, a pushed
//! head, a CI that turns red or green, an issue labeled `agent`. Every read is conditional
//! (ETag), so a poll that finds nothing new costs no quota. The first poll only learns the state.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::wire::Client;
use crate::Error;

/// The label that hands an issue to an agent.
const AGENT_LABEL: &str = "agent";

/// One thing that happened, with the number of the pull request or of the issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubEvent {
    PrOpened(u64),
    PrUpdated(u64),
    CiRed(u64),
    CiGreen(u64),
    IssueLabeled(u64),
}

impl GithubEvent {
    /// The name a trigger asks for.
    pub fn kind(self) -> &'static str {
        match self {
            Self::PrOpened(_) => "pr_opened",
            Self::PrUpdated(_) => "pr_updated",
            Self::CiRed(_) => "ci_red",
            Self::CiGreen(_) => "ci_green",
            Self::IssueLabeled(_) => "issue_labeled",
        }
    }

    pub fn number(self) -> u64 {
        match self {
            Self::PrOpened(n)
            | Self::PrUpdated(n)
            | Self::CiRed(n)
            | Self::CiGreen(n)
            | Self::IssueLabeled(n) => n,
        }
    }
}

/// The events of one repository, between two polls.
pub struct GithubEvents {
    repo: String,
    client: Client,
    primed: bool,
    /// The head of each open pull request.
    heads: HashMap<u64, String>,
    /// The last settled CI of each open pull request: true is green.
    ci: HashMap<u64, bool>,
    labeled: HashSet<u64>,
}

impl GithubEvents {
    pub fn new(repo: impl Into<String>) -> Self {
        Self::at("https://api.github.com", repo)
    }

    pub fn at(api: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            client: Client::new(api.into()),
            primed: false,
            heads: HashMap::new(),
            ci: HashMap::new(),
            labeled: HashSet::new(),
        }
    }

    pub fn repo(&self) -> &str {
        &self.repo
    }

    /// What changed since the last poll.
    pub async fn poll(&mut self) -> Result<Vec<GithubEvent>, Error> {
        let mut events = Vec::new();
        let pulls = self
            .client
            .pages(&format!("/repos/{}/pulls?state=open", self.repo))
            .await?;
        let mut heads = HashMap::new();
        for pull in &pulls {
            let (Some(number), Some(sha)) = (pull["number"].as_u64(), pull["head"]["sha"].as_str())
            else {
                continue;
            };
            match self.heads.get(&number) {
                None => events.push(GithubEvent::PrOpened(number)),
                Some(before) if before != sha => events.push(GithubEvent::PrUpdated(number)),
                Some(_) => {}
            }
            heads.insert(number, sha.to_owned());
        }
        for (&number, sha) in &heads {
            let runs = self
                .client
                .pages(&format!(
                    "/repos/{}/commits/{sha}/check-runs",
                    self.repo
                ))
                .await?;
            let Some(green) = runs.first().and_then(settled) else {
                continue;
            };
            if self.ci.insert(number, green) != Some(green) {
                events.push(if green {
                    GithubEvent::CiGreen(number)
                } else {
                    GithubEvent::CiRed(number)
                });
            }
        }
        self.ci.retain(|number, _| heads.contains_key(number));
        self.heads = heads;
        let issues = self
            .client
            .pages(&format!(
                "/repos/{}/issues?state=open&labels={AGENT_LABEL}",
                self.repo
            ))
            .await?;
        let labeled: HashSet<u64> = issues
            .iter()
            .filter(|issue| issue.get("pull_request").is_none())
            .filter_map(|issue| issue["number"].as_u64())
            .collect();
        events.extend(
            labeled
                .difference(&self.labeled)
                .map(|&n| GithubEvent::IssueLabeled(n)),
        );
        self.labeled = labeled;
        if !std::mem::replace(&mut self.primed, true) {
            return Ok(Vec::new());
        }
        Ok(events)
    }
}

/// Green or red once every run of the commit is over; `None` while one is still running.
fn settled(answer: &Value) -> Option<bool> {
    let runs = answer["check_runs"].as_array()?;
    if runs.is_empty() || runs.iter().any(|run| run["status"] != "completed") {
        return None;
    }
    Some(runs.iter().all(|run| {
        matches!(
            run["conclusion"].as_str(),
            Some("success" | "neutral" | "skipped")
        )
    }))
}
