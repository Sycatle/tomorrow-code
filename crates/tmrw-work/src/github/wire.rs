//! The REST side of the adapter: authentication, conditional reads, quota, and the reading of
//! the JSON GitHub answers with.

use std::collections::HashMap;

use serde_json::Value;
use tmrw_policy::SecretScanner;

use crate::{Error, Objective, Snapshot, Ticket, TicketRef, TicketState};

pub(super) const WORKING_LABEL: &str = "tmrw:working";

/// A reqwest client that remembers the ETag and the answer of each page it read.
pub(super) struct Client {
    api: String,
    http: reqwest::Client,
    cache: HashMap<String, (String, Vec<Value>)>,
}

impl Client {
    pub(super) fn new(api: String) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
            http: reqwest::Client::new(),
            cache: HashMap::new(),
        }
    }

    /// `gh auth token`, then `GH_TOKEN`; read at each use, never stored.
    async fn token() -> Option<String> {
        let gh = tokio::process::Command::new("gh")
            .args(["auth", "token"])
            .output()
            .await
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
        gh.filter(|token| !token.is_empty())
            .or_else(|| std::env::var("GH_TOKEN").ok().filter(|t| !t.is_empty()))
    }

    /// One write, or one plain read, answered by a JSON object (`Null` when there is no body).
    pub(super) async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Error> {
        let url = format!("{}{path}", self.api);
        let mut request = self
            .http
            .request(method, &url)
            .header("accept", "application/vnd.github+json")
            .header("user-agent", "tmrw")
            .header("x-github-api-version", "2022-11-28");
        if let Some(token) = Self::token().await {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| Error::Github(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Github(format!("{url}: {status}")));
        }
        let text = response
            .text()
            .await
            .map_err(|e| Error::Github(e.to_string()))?;
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// All the pages of a list endpoint, each read conditionally.
    pub(super) async fn pages(&mut self, path: &str) -> Result<Vec<Value>, Error> {
        let token = Self::token().await;
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1.. {
            let url = format!("{}{path}{sep}per_page=100&page={page}", self.api);
            let items = self.page(&url, token.as_deref()).await?;
            let last = items.len() < 100;
            all.extend(items);
            if last {
                break;
            }
        }
        Ok(all)
    }

    async fn page(&mut self, url: &str, token: Option<&str>) -> Result<Vec<Value>, Error> {
        let mut request = self
            .http
            .get(url)
            .header("accept", "application/vnd.github+json")
            .header("user-agent", "tmrw")
            .header("x-github-api-version", "2022-11-28");
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        if let Some((etag, _)) = self.cache.get(url) {
            request = request.header("if-none-match", etag);
        }
        let response = request
            .send()
            .await
            .map_err(|e| Error::Github(e.to_string()))?;
        let status = response.status();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        if status == reqwest::StatusCode::NOT_MODIFIED
            && let Some((_, items)) = self.cache.get(url)
        {
            return Ok(items.clone());
        }
        if (status.as_u16() == 403 || status.as_u16() == 429)
            && header("x-ratelimit-remaining").as_deref() == Some("0")
        {
            let reset = header("x-ratelimit-reset").unwrap_or_default();
            return Err(Error::Github(format!(
                "rate limit reached, resets at {reset}"
            )));
        }
        if !status.is_success() {
            return Err(Error::Github(format!("{url}: {status}")));
        }
        let etag = header("etag");
        let body = response
            .text()
            .await
            .map_err(|e| Error::Github(e.to_string()))?;
        let items = match serde_json::from_str::<Value>(&body) {
            Ok(Value::Array(items)) => items,
            Ok(object @ Value::Object(_)) => vec![object],
            _ => return Err(Error::Github(format!("{url}: not a list"))),
        };
        if let Some(etag) = etag {
            self.cache.insert(url.to_owned(), (etag, items.clone()));
        }
        Ok(items)
    }
}

/// The fields of an issue the adapter reads.
pub(super) struct Issue {
    pub(super) number: u64,
    pub(super) is_pull: bool,
    pub(super) sub_issues: u64,
    pub(super) updated_at: String,
    title: String,
    body: String,
    closed: bool,
    closed_at: Option<i64>,
    labels: Vec<String>,
    assignee: Option<String>,
    url: String,
    milestone: Option<String>,
}

impl Issue {
    pub(super) fn read(json: &Value) -> Option<Self> {
        let text = |v: &Value| v.as_str().map(str::to_owned);
        Some(Self {
            number: json["number"].as_u64()?,
            is_pull: json.get("pull_request").is_some(),
            sub_issues: json["sub_issues_summary"]["total"].as_u64().unwrap_or(0),
            updated_at: text(&json["updated_at"]).unwrap_or_default(),
            title: text(&json["title"])?,
            body: text(&json["body"]).unwrap_or_default(),
            closed: json["state"] == "closed",
            closed_at: json["closed_at"].as_str().and_then(parse_time),
            labels: json["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| text(&l["name"]))
                .collect(),
            assignee: text(&json["assignee"]["login"]),
            url: text(&json["html_url"]).unwrap_or_default(),
            milestone: text(&json["milestone"]["title"]),
        })
    }
}

/// A merged PR that closes issues: `Closes #n`, `Fixes #n`, `Resolves #n`.
fn closed_by(pulls: &[Value]) -> HashMap<u64, (String, i64)> {
    let mut proofs = HashMap::new();
    for pull in pulls {
        let Some(merged) = pull["merged_at"].as_str().and_then(parse_time) else {
            continue;
        };
        let url = pull["html_url"].as_str().unwrap_or_default();
        let text = format!(
            "{} {}",
            pull["title"].as_str().unwrap_or_default(),
            pull["body"].as_str().unwrap_or_default()
        )
        .to_lowercase();
        let words: Vec<&str> = text.split_whitespace().collect();
        for pair in words.windows(2) {
            let keyword = matches!(
                pair[0].trim_end_matches(':'),
                "close"
                    | "closes"
                    | "closed"
                    | "fix"
                    | "fixes"
                    | "fixed"
                    | "resolve"
                    | "resolves"
                    | "resolved"
            );
            let number = pair[1]
                .strip_prefix('#')
                .map(|n| n.trim_end_matches(|c: char| !c.is_ascii_digit()))
                .and_then(|n| n.parse::<u64>().ok());
            if let (true, Some(number)) = (keyword, number) {
                proofs.insert(number, (url.to_owned(), merged));
            }
        }
    }
    proofs
}

pub(super) fn snapshot(
    milestones: &[Value],
    issues: &[Issue],
    pulls: &[Value],
    comments: &[Value],
    parents: &HashMap<u64, u64>,
) -> Snapshot {
    let objectives = milestones
        .iter()
        .filter_map(|m| {
            let objective = Objective::new(m["title"].as_str()?);
            Some(match m["due_on"].as_str().and_then(parse_time) {
                Some(due) => objective.due_on(due),
                None => objective,
            })
        })
        .collect();
    let proofs = closed_by(pulls);
    let mut discussion: HashMap<u64, Vec<&str>> = HashMap::new();
    for comment in comments {
        let number = comment["issue_url"]
            .as_str()
            .and_then(|u| u.rsplit('/').next())
            .and_then(|n| n.parse::<u64>().ok());
        if let (Some(number), Some(text)) = (number, comment["body"].as_str()) {
            discussion.entry(number).or_default().push(text);
        }
    }
    let scanner = SecretScanner::shared();
    let tickets = issues
        .iter()
        .map(|issue| {
            let working = issue.labels.iter().any(|l| l == WORKING_LABEL);
            let state = match (issue.closed, working) {
                (true, _) => TicketState::Delivered,
                (false, true) => TicketState::Working,
                (false, false) => TicketState::Todo,
            };
            let mut ticket = Ticket::new(TicketRef::issue(issue.number), &issue.title, state)
                .labelled(issue.labels.clone())
                .assigned_to(issue.assignee.clone())
                .at_url(&issue.url);
            if let Some(milestone) = &issue.milestone {
                ticket = ticket.in_objective(milestone);
            }
            if let Some(parent) = parents.get(&issue.number) {
                ticket = ticket.under(TicketRef::issue(*parent));
            }
            if issue.closed {
                match proofs.get(&issue.number) {
                    Some((url, merged)) => ticket = ticket.delivered_on(*merged).proved_by(url),
                    None => {
                        if let Some(at) = issue.closed_at {
                            ticket = ticket.delivered_on(at);
                        }
                    }
                }
            }
            let mut body = issue.body.clone();
            for text in discussion.get(&issue.number).into_iter().flatten() {
                body.push_str("\n\n");
                body.push_str(text);
            }
            scanner.mask(&mut body);
            ticket.with_untrusted_body(body)
        })
        .collect();
    Snapshot::new(objectives, tickets)
}

/// `2026-12-03T10:00:00Z` as milliseconds since the epoch.
fn parse_time(text: &str) -> Option<i64> {
    let (date, time) = text.split_once('T').unwrap_or((text, "00:00:00"));
    let mut d = date.split('-').map(|n| n.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let mut t = time
        .trim_end_matches('Z')
        .split(':')
        .map(|n| n.parse::<i64>());
    let (h, min, s) = (
        t.next()?.ok()?,
        t.next()?.ok()?,
        t.next().and_then(Result::ok).unwrap_or(0),
    );
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + min) * 60_000 + s * 1000)
}
