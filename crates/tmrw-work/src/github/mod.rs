//! GitHub Issues as a source, read only (decisions D5 and D7): milestones are objectives, issues
//! are tickets, sub-issues are the children of an epic, and a merged PR that closes an issue is
//! the proof of its delivery. The token comes from `gh auth token`, then `GH_TOKEN`, and is never
//! kept. Every read is conditional (ETag), so a poll that finds nothing new costs no quota.

mod wire;

use std::collections::HashMap;

use crate::{Error, NewTicket, Snapshot, TicketRef, TicketSource, TicketState};
use wire::{Client, Issue};

/// The issues of one repository.
pub struct GithubSource {
    id: String,
    repo: String,
    client: Client,
}

impl GithubSource {
    /// Reads `owner/repo` on github.com.
    pub fn new(repo: impl Into<String>) -> Self {
        Self::at("https://api.github.com", repo)
    }

    /// Reads `owner/repo` on the server at `api` (an enterprise host, a fake server).
    pub fn at(api: impl Into<String>, repo: impl Into<String>) -> Self {
        let repo = repo.into();
        Self {
            id: format!("github:{repo}"),
            client: Client::new(api.into()),
            repo,
        }
    }

    fn path(&self, tail: &str) -> String {
        format!("/repos/{}/{tail}", self.repo)
    }
}

impl TicketSource for GithubSource {
    fn id(&self) -> &str {
        &self.id
    }

    async fn snapshot(&mut self) -> Result<Snapshot, Error> {
        let milestones = self.client.pages(&self.path("milestones?state=all")).await?;
        let issues = self.client.pages(&self.path("issues?state=all")).await?;
        let pulls = self.client.pages(&self.path("pulls?state=closed")).await?;
        let comments = self.client.pages(&self.path("issues/comments")).await?;
        let issues: Vec<Issue> = issues
            .iter()
            .filter_map(Issue::read)
            .filter(|issue| !issue.is_pull)
            .collect();

        let mut parents: HashMap<u64, u64> = HashMap::new();
        for issue in issues.iter().filter(|issue| issue.sub_issues > 0) {
            let path = self.path(&format!("issues/{}/sub_issues", issue.number));
            for child in self.client.pages(&path).await? {
                if let Some(number) = child["number"].as_u64() {
                    parents.insert(number, issue.number);
                }
            }
        }
        Ok(wire::snapshot(&milestones, &issues, &pulls, &comments, &parents))
    }

    async fn create(&mut self, _: NewTicket) -> Result<TicketRef, Error> {
        Err(Error::ReadOnly("the GitHub adapter"))
    }

    async fn set_state(&mut self, _: &TicketRef, _: TicketState) -> Result<(), Error> {
        Err(Error::ReadOnly("the GitHub adapter"))
    }

    async fn assign(&mut self, _: &TicketRef, _: Option<&str>) -> Result<(), Error> {
        Err(Error::ReadOnly("the GitHub adapter"))
    }
}
