//! GitHub Issues as a source (decisions D5, D6 and D7): milestones are objectives, issues
//! are tickets, sub-issues are the children of an epic, and a merged PR that closes an issue is
//! the proof of its delivery. The token comes from `gh auth token`, then `GH_TOKEN`, and is never
//! kept. Every read is conditional (ETag), so a poll that finds nothing new costs no quota.
//!
//! The writes are states only (D6): the `tmrw:working` label and the assignee on taking, closing
//! on delivery, reopening when it is undone, an issue only on an explicit request. A write checks
//! `updated_at` against what the last snapshot saw and refuses a changed issue ([`Error::Conflict`]):
//! the synchronisation then reports the conflict. The policy ([`tracker_write`]) may ask first.

mod events;
mod wire;

use std::collections::HashMap;

use crate::{Error, NewTicket, Snapshot, TicketRef, TicketSource, TicketState};
pub use events::{GithubEvent, GithubEvents};
use reqwest::Method;
use serde_json::{Value, json};
use tmrw_policy::{Decision, TrackerWrite, tracker_write};
use wire::{Client, Issue, WORKING_LABEL};

/// The issues of one repository.
pub struct GithubSource {
    id: String,
    repo: String,
    client: Client,
    /// The `updated_at` of each issue at the last snapshot.
    seen: HashMap<u64, String>,
    approved: bool,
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
            seen: HashMap::new(),
            approved: false,
        }
    }

    /// A person approved the next write the policy asks about.
    pub fn approve_next(&mut self) {
        self.approved = true;
    }

    fn path(&self, tail: &str) -> String {
        format!("/repos/{}/{tail}", self.repo)
    }

    fn number(ticket: &TicketRef) -> Result<u64, Error> {
        ticket
            .as_str()
            .strip_prefix('#')
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| Error::UnknownTicket(ticket.to_string()))
    }

    /// Asks the policy about `write`; a question stands until a person approves.
    async fn permit(&mut self, write: TrackerWrite) -> Result<(), Error> {
        let path = format!("/repos/{}", self.repo);
        let repo = self.client.send(Method::GET, &path, None).await?;
        let public = repo["private"] != true;
        let approved = std::mem::take(&mut self.approved);
        match tracker_write(write, public) {
            Decision::Allow => Ok(()),
            Decision::Ask(_) if approved => Ok(()),
            Decision::Ask(ask) => Err(Error::Approval(ask.reason().to_owned())),
            Decision::Deny(deny) => Err(Error::Approval(deny.reason().to_owned())),
        }
    }

    /// Reads the issue again and refuses the write when it moved since the last snapshot.
    async fn fresh(&mut self, number: u64) -> Result<Value, Error> {
        let issue = self
            .client
            .send(Method::GET, &self.path(&format!("issues/{number}")), None)
            .await?;
        let now = issue["updated_at"].as_str().unwrap_or_default();
        match self.seen.get(&number) {
            Some(before) if before != now => Err(Error::Conflict(format!("#{number}"))),
            _ => Ok(issue),
        }
    }

    async fn remembered(&mut self, number: u64) -> Result<(), Error> {
        let issue = self
            .client
            .send(Method::GET, &self.path(&format!("issues/{number}")), None)
            .await?;
        if let Some(at) = issue["updated_at"].as_str() {
            self.seen.insert(number, at.to_owned());
        }
        Ok(())
    }

    async fn patch(&mut self, number: u64, body: Value) -> Result<(), Error> {
        let path = self.path(&format!("issues/{number}"));
        self.client.send(Method::PATCH, &path, Some(body)).await?;
        self.remembered(number).await
    }
}

impl TicketSource for GithubSource {
    fn id(&self) -> &str {
        &self.id
    }

    async fn snapshot(&mut self) -> Result<Snapshot, Error> {
        let milestones = self
            .client
            .pages(&self.path("milestones?state=all"))
            .await?;
        let issues = self.client.pages(&self.path("issues?state=all")).await?;
        let pulls = self.client.pages(&self.path("pulls?state=closed")).await?;
        let comments = self.client.pages(&self.path("issues/comments")).await?;
        let issues: Vec<Issue> = issues
            .iter()
            .filter_map(Issue::read)
            .filter(|issue| !issue.is_pull)
            .collect();
        self.seen = issues
            .iter()
            .map(|issue| (issue.number, issue.updated_at.clone()))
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
        Ok(wire::snapshot(
            &milestones,
            &issues,
            &pulls,
            &comments,
            &parents,
        ))
    }

    async fn create(&mut self, ticket: NewTicket) -> Result<TicketRef, Error> {
        self.permit(TrackerWrite::Create).await?;
        let mut body = json!({ "title": ticket.title });
        if let Some(objective) = &ticket.objective {
            let milestones = self
                .client
                .pages(&self.path("milestones?state=all"))
                .await?;
            let number = milestones
                .iter()
                .find(|m| m["title"] == objective.as_str())
                .and_then(|m| m["number"].as_u64());
            body["milestone"] = json!(number);
        }
        let made = self
            .client
            .send(Method::POST, &self.path("issues"), Some(body))
            .await?;
        let number = made["number"]
            .as_u64()
            .ok_or_else(|| Error::Github("the created issue has no number".to_owned()))?;
        if let (Some(parent), Some(id)) = (&ticket.parent, made["id"].as_u64()) {
            let parent = Self::number(parent)?;
            let path = self.path(&format!("issues/{parent}/sub_issues"));
            self.client
                .send(Method::POST, &path, Some(json!({ "sub_issue_id": id })))
                .await?;
        }
        self.remembered(number).await?;
        Ok(TicketRef::issue(number))
    }

    async fn set_state(&mut self, ticket: &TicketRef, state: TicketState) -> Result<(), Error> {
        let number = Self::number(ticket)?;
        let write = match state {
            TicketState::Delivered => TrackerWrite::Close,
            TicketState::Working | TicketState::Waiting | TicketState::Paused => TrackerWrite::Take,
            TicketState::Todo => TrackerWrite::Reopen,
        };
        self.permit(write).await?;
        let issue = self.fresh(number).await?;
        let closed = issue["state"] == "closed";
        let labels = self.path(&format!("issues/{number}/labels"));
        match state {
            TicketState::Working | TicketState::Waiting | TicketState::Paused => {
                self.client
                    .send(
                        Method::POST,
                        &labels,
                        Some(json!({ "labels": [WORKING_LABEL] })),
                    )
                    .await?;
                if closed {
                    return self.patch(number, json!({ "state": "open" })).await;
                }
            }
            TicketState::Delivered | TicketState::Todo => {
                // The label may be absent: that is not a failure.
                let _ = self
                    .client
                    .send(Method::DELETE, &format!("{labels}/{WORKING_LABEL}"), None)
                    .await;
                let wanted = state == TicketState::Delivered;
                if wanted != closed {
                    let body = match wanted {
                        true => json!({ "state": "closed", "state_reason": "completed" }),
                        false => json!({ "state": "open" }),
                    };
                    return self.patch(number, body).await;
                }
            }
        }
        self.remembered(number).await
    }

    async fn assign(&mut self, ticket: &TicketRef, assignee: Option<&str>) -> Result<(), Error> {
        let number = Self::number(ticket)?;
        self.permit(TrackerWrite::Take).await?;
        self.fresh(number).await?;
        let assignees: Vec<&str> = assignee.into_iter().collect();
        self.patch(number, json!({ "assignees": assignees })).await
    }
}
