//! The work of a group ticket that touches several of its repositories: one branch and, at the
//! delivery, one pull request per repository touched. The pull requests cite each other and tmrw
//! follows them as one set, which merges only when all of them are ready, in the order declared,
//! and stops at the first failure with a question in the inbox.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Runs `git` and `gh`; the tests put a fake in its place, so no pull request is ever opened.
pub(super) trait Launcher {
    /// The standard output of `program args` run in `dir`, else what it said on error.
    fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String>;
}

/// The `git` and `gh` of the machine.
pub(super) struct System;

impl Launcher for System {
    fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
        let output = Command::new(program)
            .args(args)
            .current_dir(dir)
            .output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }
}

/// Where one pull request of a set stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub(super) enum PrState {
    /// The branch is open, no pull request yet.
    Branch,
    /// Checks running or a review awaited.
    Pending,
    /// Green, and approved when the autonomy asks for it.
    Ready,
    /// A red check, changes requested, a closed pull request or a failed merge.
    Failed(String),
    Merged,
}

/// One repository of the set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Member {
    repo: PathBuf,
    #[serde(default)]
    url: Option<String>,
    state: PrState,
    /// The session worktree the agent works the branch in; the person's copy is never touched.
    #[serde(default)]
    worktree: Option<PathBuf>,
}

impl Member {
    pub(super) fn repo(&self) -> &Path {
        &self.repo
    }

    pub(super) fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    pub(super) fn state(&self) -> &PrState {
        &self.state
    }

    /// Where the agent works this repository: its session worktree once the work started.
    pub(super) fn workdir(&self) -> &Path {
        self.worktree.as_deref().unwrap_or(&self.repo)
    }

    /// The number of its pull request, read from its link.
    pub(super) fn number(&self) -> Option<u32> {
        self.url.as_deref()?.rsplit('/').next()?.parse().ok()
    }

    fn name(&self) -> String {
        name_of(&self.repo)
    }
}

/// What a pass of [`PrSet::coordinate`] came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Step {
    /// Some pull request is not ready yet.
    Waiting,
    /// All merged, in order.
    Merged,
    /// The pull request of `repo` failed: the others wait for the person.
    Blocked { repo: String, reason: String },
}

/// The pull requests of one ticket, one per repository, in the order they merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct PrSet {
    ticket: String,
    title: String,
    branch: String,
    #[serde(default)]
    session: Option<String>,
    members: Vec<Member>,
    /// The question of the inbox about a failure is asked once.
    #[serde(default)]
    asked: bool,
}

impl PrSet {
    /// The set of `ticket` over `repos`, in the order they merge: a repository others depend on
    /// comes first.
    pub(super) fn new(ticket: &str, title: &str, repos: Vec<PathBuf>) -> Self {
        Self {
            ticket: ticket.to_owned(),
            title: title.to_owned(),
            branch: branch_of(reference_of(ticket)),
            session: None,
            members: repos
                .into_iter()
                .map(|repo| Member {
                    repo,
                    url: None,
                    state: PrState::Branch,
                    worktree: None,
                })
                .collect(),
            asked: false,
        }
    }

    pub(super) fn ticket(&self) -> &str {
        &self.ticket
    }

    pub(super) fn branch(&self) -> &str {
        &self.branch
    }

    pub(super) fn members(&self) -> &[Member] {
        &self.members
    }

    pub(super) fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub(super) fn worked_by(&mut self, session: &str) {
        self.session = Some(session.to_owned());
    }

    /// Whether the pull requests are open: the delivery happened.
    pub(super) fn delivered(&self) -> bool {
        self.members.iter().any(|member| member.url.is_some())
    }

    pub(super) fn settled(&self) -> bool {
        self.members
            .iter()
            .all(|member| member.state == PrState::Merged)
    }

    /// Opens the branch of the ticket in every repository, each in a session worktree of the pool
    /// the sessions use, so the person's copy keeps its branch, index and files. A worktree
    /// already open is kept.
    ///
    /// # Errors
    /// The repository whose worktree could not be made, and why.
    pub(super) async fn start(&mut self) -> Result<(), String> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let name = self.branch.replace('/', "-");
        for member in &mut self.members {
            if member.worktree.as_deref().is_some_and(Path::is_dir) {
                continue;
            }
            let service = tmrw_worktree::Worktrees::new(
                tmrw_hooks::Hooks::default(),
                tmrw_worktree::WorktreeSettings::load(&member.repo, home.as_deref()),
            );
            let made = service
                .create(tmrw_worktree::Request {
                    owner: &name,
                    session: &name,
                    launch: &member.repo,
                    name: &name,
                    branch: &self.branch,
                    what: "worktree",
                    pooled: true,
                })
                .await
                .map_err(|error| format!("{}: {error}", member.name()))?;
            member.worktree = Some(made.path);
        }
        Ok(())
    }

    /// Once the set merged: the worktrees to give back, with their repository; forgotten here.
    pub(super) fn release(&mut self) -> Vec<(PathBuf, PathBuf)> {
        if !self.settled() {
            return Vec::new();
        }
        self.members
            .iter_mut()
            .filter_map(|member| Some((member.repo.clone(), member.worktree.take()?)))
            .collect()
    }

    /// The delivery: pushes the branch and opens a pull request in each repository the work
    /// touched (the others leave the set), then writes in each one the links of the others.
    ///
    /// # Errors
    /// The repository whose push or pull request failed, and why.
    pub(super) fn deliver(&mut self, launcher: &dyn Launcher) -> Result<(), String> {
        let range = format!("origin/HEAD...{}", self.branch);
        let touched = |member: &Member| {
            launcher
                .run(&member.repo, "git", &["rev-list", "--count", &range])
                .is_ok_and(|count| count.trim() != "0")
        };
        // Nothing committed yet (a session idle before its first commit): the set waits.
        if !self.members.iter().any(touched) {
            return Ok(());
        }
        self.members.retain(touched);
        let reference = reference_of(&self.ticket);
        let title = format!("{} ({reference})", self.title);
        for member in self
            .members
            .iter_mut()
            .filter(|member| member.url.is_none())
        {
            let name = member.name();
            launcher
                .run(
                    &member.repo,
                    "git",
                    &["push", "--quiet", "-u", "origin", &self.branch],
                )
                .map_err(|error| format!("{name}: {error}"))?;
            let url = launcher
                .run(
                    &member.repo,
                    "gh",
                    &[
                        "pr",
                        "create",
                        "--head",
                        &self.branch,
                        "--title",
                        &title,
                        "--body",
                        &format!("Ticket {reference}."),
                    ],
                )
                .map_err(|error| format!("{name}: {error}"))?;
            member.url = url
                .lines()
                .rev()
                .find(|line| line.starts_with("http"))
                .map(str::to_owned);
            member.state = PrState::Pending;
        }
        for at in 0..self.members.len() {
            let body = self.body(at);
            let member = &self.members[at];
            let Some(url) = member.url.as_deref() else {
                continue;
            };
            launcher
                .run(&member.repo, "gh", &["pr", "edit", url, "--body", &body])
                .map_err(|error| format!("{}: {error}", member.name()))?;
        }
        Ok(())
    }

    /// The description of the pull request at `at`: the ticket and the other pull requests of the
    /// set, in the order they merge.
    pub(super) fn body(&self, at: usize) -> String {
        let mut body = format!(
            "Ticket {}.\n\nPart of a set of {} pull requests that merge together, in this order:\n",
            reference_of(&self.ticket),
            self.members.len()
        );
        for (index, member) in self.members.iter().enumerate() {
            let link = member.url.as_deref().unwrap_or("(no pull request yet)");
            let this = if index == at { " (this one)" } else { "" };
            body.push_str(&format!("{}. {}: {link}{this}\n", index + 1, member.name()));
        }
        body
    }

    /// Reads where each pull request stands; `approval` when the autonomy asks for an approved
    /// review before the merge.
    pub(super) fn refresh(&mut self, launcher: &dyn Launcher, approval: bool) {
        for member in &mut self.members {
            let Some(url) = member.url.as_deref() else {
                continue;
            };
            if member.state == PrState::Merged || matches!(member.state, PrState::Failed(_)) {
                continue;
            }
            let read = launcher.run(
                &member.repo,
                "gh",
                &[
                    "pr",
                    "view",
                    url,
                    "--json",
                    "state,reviewDecision,statusCheckRollup",
                ],
            );
            if let Ok(text) = read
                && let Ok(view) = serde_json::from_str::<Value>(&text)
            {
                member.state = state_of(&view, approval);
            }
        }
    }

    /// Reads the set and, once every pull request is ready, merges them in order; a failure on
    /// one stops the others.
    pub(super) fn coordinate(&mut self, launcher: &dyn Launcher, approval: bool) -> Step {
        self.refresh(launcher, approval);
        if let Some(step) = self.blocked() {
            return step;
        }
        let ready = |state: &PrState| matches!(state, PrState::Ready | PrState::Merged);
        if !self.delivered() || !self.members.iter().all(|member| ready(&member.state)) {
            return Step::Waiting;
        }
        for member in &mut self.members {
            if member.state == PrState::Merged {
                continue;
            }
            let url = member.url.clone().unwrap_or_default();
            match launcher.run(&member.repo, "gh", &["pr", "merge", &url, "--squash"]) {
                Ok(_) => {
                    member.state = PrState::Merged;
                    let delete = ["push", "--quiet", "origin", "--delete", &self.branch];
                    let _ = launcher.run(&member.repo, "git", &delete);
                }
                Err(error) => {
                    member.state = PrState::Failed(format!("the merge failed: {error}"));
                    break;
                }
            }
        }
        self.blocked().unwrap_or(Step::Merged)
    }

    fn blocked(&self) -> Option<Step> {
        self.members.iter().find_map(|member| match &member.state {
            PrState::Failed(reason) => Some(Step::Blocked {
                repo: member.name(),
                reason: reason.clone(),
            }),
            _ => None,
        })
    }

    /// Whether the question about the failure is still to ask; marks it asked.
    pub(super) fn ask_once(&mut self) -> bool {
        !std::mem::replace(&mut self.asked, true)
    }

    /// After the person's answer: the failed pull requests are read again.
    pub(super) fn retry(&mut self) {
        for member in &mut self.members {
            if matches!(member.state, PrState::Failed(_)) {
                member.state = PrState::Pending;
            }
        }
        self.asked = false;
    }
}

/// Where a pull request `gh pr view --json` describes stands.
fn state_of(view: &Value, approval: bool) -> PrState {
    match view["state"].as_str() {
        Some("MERGED") => return PrState::Merged,
        Some("CLOSED") => return PrState::Failed("closed without merge".to_owned()),
        _ => {}
    }
    let checks = view["statusCheckRollup"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let verdict = |check: &Value| {
        check["conclusion"]
            .as_str()
            .or_else(|| check["state"].as_str())
            .unwrap_or("")
            .to_ascii_uppercase()
    };
    if let Some(red) = checks.iter().find(|check| {
        matches!(
            verdict(check).as_str(),
            "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT"
        )
    }) {
        let name = red["name"]
            .as_str()
            .or_else(|| red["context"].as_str())
            .unwrap_or("a check");
        return PrState::Failed(format!("{name} is red"));
    }
    let review = view["reviewDecision"].as_str().unwrap_or("");
    if review == "CHANGES_REQUESTED" {
        return PrState::Failed("changes requested".to_owned());
    }
    let green = checks
        .iter()
        .all(|check| matches!(verdict(check).as_str(), "SUCCESS" | "NEUTRAL" | "SKIPPED"));
    if green && (!approval || review == "APPROVED") {
        PrState::Ready
    } else {
        PrState::Pending
    }
}

/// The reference of the ticket whose id is `ticket` (`<source> <reference>`).
fn reference_of(ticket: &str) -> &str {
    ticket.rsplit(' ').next().unwrap_or(ticket)
}

/// The branch of a ticket: `tmrw/` and its reference, in letters, digits and dashes.
fn branch_of(ticket: &str) -> String {
    let slug: String = ticket
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug: Vec<&str> = slug.split('-').filter(|part| !part.is_empty()).collect();
    format!("tmrw/{}", slug.join("-"))
}

fn name_of(repo: &Path) -> String {
    repo.file_name().map_or_else(
        || repo.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The repositories of the group a ticket touches: those its labels choose (`repo:<name>`), else
/// those its title names, else all of them; in the order of the labels, else of the group.
pub(super) fn deduce(title: &str, labels: &[String], candidates: &[PathBuf]) -> Vec<PathBuf> {
    let find = |name: &str| {
        candidates
            .iter()
            .find(|repo| name_of(repo).eq_ignore_ascii_case(name))
            .cloned()
    };
    let chosen: Vec<PathBuf> = labels
        .iter()
        .filter_map(|label| label.strip_prefix("repo:"))
        .filter_map(|name| find(name.trim()))
        .collect();
    if !chosen.is_empty() {
        return chosen;
    }
    let words: Vec<String> = title
        .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == '.'))
        .map(str::to_ascii_lowercase)
        .collect();
    let named: Vec<PathBuf> = candidates
        .iter()
        .filter(|repo| words.contains(&name_of(repo).to_ascii_lowercase()))
        .cloned()
        .collect();
    if named.is_empty() {
        candidates.to_vec()
    } else {
        named
    }
}

/// The sets tmrw follows, by ticket, kept next to the journal.
pub(super) struct PrSets {
    file: PathBuf,
}

impl PrSets {
    pub(super) fn new(data: &Path) -> Self {
        Self {
            file: data.join("pr-sets.json"),
        }
    }

    pub(super) fn all(&self) -> BTreeMap<String, PrSet> {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub(super) fn get(&self, ticket: &str) -> Option<PrSet> {
        self.all().remove(ticket)
    }

    /// Keeps `set` in place of the one of its ticket.
    pub(super) fn put(&self, set: &PrSet) {
        let mut all = self.all();
        all.insert(set.ticket.clone(), set.clone());
        self.write(&all);
    }

    /// The repositories of `group` the ticket touches, chosen before its work starts; none
    /// forgets the choice.
    ///
    /// # Errors
    /// The work started, or a repository is not of the group.
    pub(super) fn choose(
        &self,
        ticket: &str,
        title: &str,
        group: &[PathBuf],
        repos: Vec<PathBuf>,
    ) -> Result<(), String> {
        if self.get(ticket).is_some_and(|set| set.session().is_some()) {
            return Err("the work on this ticket has started".to_owned());
        }
        if let Some(stray) = repos.iter().find(|repo| !group.contains(repo)) {
            return Err(format!(
                "{} is not a repository of the group",
                stray.display()
            ));
        }
        if repos.is_empty() {
            self.remove(ticket);
        } else {
            self.put(&PrSet::new(ticket, title, repos));
        }
        Ok(())
    }

    /// Forgets the set of `ticket`.
    pub(super) fn remove(&self, ticket: &str) {
        let mut all = self.all();
        if all.remove(ticket).is_some() {
            self.write(&all);
        }
    }

    fn write(&self, all: &BTreeMap<String, PrSet>) {
        if let Ok(text) = serde_json::to_string_pretty(all) {
            let fresh = self.file.with_extension("json.new");
            if std::fs::write(&fresh, text).is_ok() {
                let _ = std::fs::rename(&fresh, &self.file);
            }
        }
    }
}

/// `ticket.repos` from a screen: `ticket` (its reference, or its source and reference) among the
/// tickets of `root`, and `repos` named by their folder name or path; returns the ones kept.
pub(super) fn choose_for(
    data: &Path,
    work: &super::work::Work,
    params: &Value,
) -> Result<Value, String> {
    let root = PathBuf::from(params["root"].as_str().unwrap_or_default());
    let wanted = params["ticket"].as_str().unwrap_or_default().trim();
    let wanted = wanted.trim_start_matches('#');
    let watched = work
        .tickets(std::slice::from_ref(&root))
        .into_iter()
        .find(|watched| {
            let ticket = &watched.row.ticket;
            ticket.reference.trim_start_matches('#') == wanted
                || format!("{} {}", ticket.source, ticket.reference) == wanted
        })
        .ok_or_else(|| format!("no ticket {wanted} in {}", root.display()))?;
    let group = crate::projects::SessionGroup::of(data, &watched.root)
        .ok_or("this ticket is not in a group of repositories")?;
    let repos = params["repos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|repo| {
            group
                .paths()
                .iter()
                .find(|path| name_of(path) == repo || path.as_path() == Path::new(repo))
                .cloned()
                .ok_or_else(|| format!("{repo} is not a repository of the group"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ticket = &watched.row.ticket;
    let id = format!("{} {}", ticket.source, ticket.reference);
    let names: Vec<String> = repos.iter().map(|repo| name_of(repo)).collect();
    PrSets::new(data).choose(&id, &ticket.title, group.paths(), repos)?;
    Ok(serde_json::json!({ "ticket": id, "repos": names }))
}

/// How often the daemon reads the sets.
const EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Follows the sets in the daemon: delivers the work of a session that ended, merges a set once
/// ready, asks the person about a failure.
pub(super) struct Coordinator {
    data: PathBuf,
    jobs: std::sync::Arc<super::jobs::Jobs>,
}

impl Coordinator {
    pub(super) fn new(data: PathBuf, jobs: std::sync::Arc<super::jobs::Jobs>) -> Self {
        Self { data, jobs }
    }

    pub(super) async fn run(self) {
        let mut tick = tokio::time::interval(EVERY);
        loop {
            tick.tick().await;
            let (data, cards) = (self.data.clone(), self.jobs.list());
            let _ = tokio::task::spawn_blocking(move || Self::pass(&data, &cards, &System)).await;
            Self::clean(&self.data).await;
        }
    }

    /// The worktrees of the sets that merged go back to the pool, their local branch with them.
    async fn clean(data: &Path) {
        let sets = PrSets::new(data);
        for (_, mut set) in sets.all() {
            let released = set.release();
            if released.is_empty() {
                continue;
            }
            let home = std::env::var_os("HOME").map(PathBuf::from);
            for (repo, path) in released {
                let service = tmrw_worktree::Worktrees::new(
                    tmrw_hooks::Hooks::default(),
                    tmrw_worktree::WorktreeSettings::load(&repo, home.as_deref()),
                );
                let session = set.session().unwrap_or_default().to_owned();
                if let Err(error) = service
                    .remove(&session, &repo, &path, Some(set.branch()))
                    .await
                {
                    tracing::warn!(%error, "the worktree of a pull request set stays");
                }
            }
            sets.put(&set);
        }
    }

    fn pass(data: &Path, cards: &[super::jobs::Card], launcher: &dyn Launcher) {
        let sets = PrSets::new(data);
        for (_, mut set) in sets.all() {
            if set.settled() {
                continue;
            }
            let Some(session) = set.session().map(str::to_owned) else {
                continue;
            };
            let running = cards
                .iter()
                .any(|card| card.id == session && busy(card.state));
            let step = if !set.delivered() {
                if running {
                    continue;
                }
                match set.deliver(launcher) {
                    Ok(()) => Step::Waiting,
                    Err(reason) => Step::Blocked {
                        repo: String::new(),
                        reason,
                    },
                }
            } else {
                let first = set
                    .members()
                    .first()
                    .map(|member| member.repo().to_path_buf());
                let approval = first.is_none_or(|repo| {
                    super::web::autonomy(&repo) == tmrw_web_types::Autonomy::Cautious
                });
                set.coordinate(launcher, approval)
            };
            if let Step::Blocked { repo, reason } = step
                && set.ask_once()
            {
                ask(data, &set, &session, &repo, &reason);
            }
            sets.put(&set);
        }
    }
}

/// Whether the session still works: an idle one (its turn ended, nothing running) delivers, as
/// an exited or gone one does.
fn busy(state: super::jobs::JobState) -> bool {
    use super::jobs::JobState;
    matches!(
        state,
        JobState::Starting | JobState::Working | JobState::Waiting | JobState::Unresponsive
    )
}

/// A question in the inbox: a pull request of the set failed, the others wait.
fn ask(data: &Path, set: &PrSet, session: &str, repo: &str, reason: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    let project = set
        .members()
        .first()
        .map(|member| member.repo().display().to_string())
        .unwrap_or_default();
    let text = if repo.is_empty() {
        format!(
            "The pull requests of ticket {} could not open: {reason}.",
            set.ticket()
        )
    } else {
        format!(
            "The pull request of {repo} for ticket {} failed: {reason}. The other pull requests of the set wait; fix it, then answer to merge the set.",
            set.ticket()
        )
    };
    if let Ok(journal) = tmrw_store::Journal::open(data.join("journal.db")) {
        let _ = journal.record_inbox(&tmrw_core::InboxEntry {
            id: crate::session::uuid(),
            session: tmrw_core::SessionId(session.to_owned()),
            project,
            kind: tmrw_core::InboxKind::Merge,
            question: serde_json::json!({ "text": text, "pr_set": set.ticket() }),
            recommendation: None,
            reversible: true,
            due_at: None,
            state: tmrw_core::InboxState::Pending,
            answer: None,
            settled_by: None,
            created_at: now,
            updated_at: now,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A `git` and a `gh` that answer from a script and write down what they were asked.
    #[derive(Default)]
    struct Fake {
        calls: RefCell<Vec<String>>,
        views: RefCell<BTreeMap<String, String>>,
        refuse: RefCell<Option<String>>,
    }

    impl Launcher for Fake {
        fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
            let repo = name_of(dir);
            let line = format!("{repo}: {program} {}", args.join(" "));
            self.calls.borrow_mut().push(line.clone());
            if self
                .refuse
                .borrow()
                .as_deref()
                .is_some_and(|it| line.contains(it))
            {
                return Err("refused".to_owned());
            }
            match (program, args.first().copied(), args.get(1).copied()) {
                ("git", Some("rev-parse"), _) => Err("no branch".to_owned()),
                ("git", Some("rev-list"), _) => Ok(if repo == "docs" { "0\n" } else { "2\n" }.to_owned()),
                ("gh", Some("pr"), Some("create")) => Ok(format!("https://github.com/acme/{repo}/pull/1{}\n", repo.len())),
                ("gh", Some("pr"), Some("view")) => Ok(self
                    .views
                    .borrow()
                    .get(&repo)
                    .cloned()
                    .unwrap_or_else(|| r#"{"state":"OPEN","reviewDecision":"","statusCheckRollup":[{"name":"ci","status":"IN_PROGRESS","conclusion":""}]}"#.to_owned())),
                _ => Ok(String::new()),
            }
        }
    }

    impl Fake {
        fn view(&self, repo: &str, json: &str) {
            self.views
                .borrow_mut()
                .insert(repo.to_owned(), json.to_owned());
        }

        fn merges(&self) -> Vec<String> {
            self.calls
                .borrow()
                .iter()
                .filter(|call| call.contains("pr merge"))
                .map(|call| call.split(':').next().unwrap_or_default().to_owned())
                .collect()
        }
    }

    const GREEN: &str = r#"{"state":"OPEN","reviewDecision":"APPROVED","statusCheckRollup":[{"name":"ci","conclusion":"SUCCESS"}]}"#;
    const UNREVIEWED: &str = r#"{"state":"OPEN","reviewDecision":"REVIEW_REQUIRED","statusCheckRollup":[{"name":"ci","conclusion":"SUCCESS"}]}"#;
    const RED: &str = r#"{"state":"OPEN","reviewDecision":"","statusCheckRollup":[{"name":"build","conclusion":"FAILURE"}]}"#;

    fn set() -> PrSet {
        let repos = ["api", "web", "docs"].map(|name| PathBuf::from("/w/acme").join(name));
        PrSet::new("github:acme/api #42", "Share the session", repos.to_vec())
    }

    #[test]
    fn the_repositories_come_from_the_labels_else_the_title_else_the_whole_group() {
        let group: Vec<PathBuf> = ["api", "web", "docs"]
            .iter()
            .map(|n| PathBuf::from("/w").join(n))
            .collect();
        let names = |repos: Vec<PathBuf>| repos.iter().map(|r| name_of(r)).collect::<Vec<_>>();
        let labels = vec![
            "repo:web".to_owned(),
            "bug".to_owned(),
            "repo:api".to_owned(),
        ];
        assert_eq!(names(deduce("x", &labels, &group)), ["web", "api"]);
        assert_eq!(
            names(deduce("Fix the login in api and web", &[], &group)),
            ["api", "web"]
        );
        assert_eq!(
            names(deduce("Something", &[], &group)),
            ["api", "web", "docs"]
        );
    }

    #[test]
    fn a_branch_per_repository_then_a_pull_request_per_repository_touched_citing_the_others() {
        let fake = Fake::default();
        let mut set = set();
        assert_eq!(set.branch(), "tmrw/42");
        set.deliver(&fake).unwrap();
        // `docs` was not touched: it leaves the set.
        let urls: Vec<&str> = set.members().iter().filter_map(Member::url).collect();
        assert_eq!(
            urls,
            [
                "https://github.com/acme/api/pull/13",
                "https://github.com/acme/web/pull/13"
            ]
        );
        let edits: Vec<String> = fake
            .calls
            .borrow()
            .iter()
            .filter(|c| c.contains("pr edit"))
            .cloned()
            .collect();
        assert_eq!(edits.len(), 2);
        for edit in &edits {
            assert!(
                edit.contains("acme/api/pull/13") && edit.contains("acme/web/pull/13"),
                "{edit}"
            );
        }
        assert_eq!(set.members()[0].number(), Some(13));
    }

    #[test]
    fn the_set_merges_only_when_all_are_ready_and_in_the_declared_order() {
        let fake = Fake::default();
        let mut set = set();
        set.deliver(&fake).unwrap();
        fake.view("api", GREEN);
        assert_eq!(set.coordinate(&fake, true), Step::Waiting);
        assert!(fake.merges().is_empty(), "web is not ready yet");

        fake.view("web", UNREVIEWED);
        assert_eq!(
            set.coordinate(&fake, true),
            Step::Waiting,
            "the autonomy asks for a review"
        );
        assert_eq!(
            set.coordinate(&fake, false),
            Step::Merged,
            "green is enough here"
        );
        assert_eq!(fake.merges(), ["api", "web"]);
        assert!(set.settled());
    }

    #[test]
    fn a_failure_on_one_blocks_the_others_and_is_asked_once() {
        let fake = Fake::default();
        let mut set = set();
        set.deliver(&fake).unwrap();
        fake.view("api", GREEN);
        fake.view("web", RED);
        assert_eq!(
            set.coordinate(&fake, false),
            Step::Blocked {
                repo: "web".to_owned(),
                reason: "build is red".to_owned()
            }
        );
        assert!(fake.merges().is_empty(), "api waits for web");
        assert!(set.ask_once());
        assert!(!set.ask_once());

        // A merge that fails half-way stops the rest.
        let fake = Fake::default();
        let mut set = set_of(&fake);
        fake.view("api", GREEN);
        fake.view("web", GREEN);
        *fake.refuse.borrow_mut() = Some("api: gh pr merge".to_owned());
        assert!(
            matches!(set.coordinate(&fake, false), Step::Blocked { repo, .. } if repo == "api")
        );
        assert_eq!(fake.merges(), ["api"], "web is not merged after api failed");
        set.retry();
        assert!(set.ask_once());
    }

    fn set_of(fake: &Fake) -> PrSet {
        let mut set = set();
        set.deliver(fake).unwrap();
        set
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        System.run(dir, "git", args).unwrap()
    }

    /// The branch, the status and the files of the person's copy.
    fn copy_of(repo: &Path) -> (String, String, String) {
        let status = git(repo, &["status", "--porcelain"])
            .lines()
            .filter(|line| *line != "?? .claude/")
            .collect::<Vec<_>>()
            .join("\n");
        (
            git(repo, &["branch", "--show-current"]),
            status,
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
        )
    }

    #[tokio::test]
    async fn the_branches_open_in_session_worktrees_and_the_copy_of_the_person_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let mut repos = Vec::new();
        for name in ["api", "web"] {
            let repo = dir.path().join(name);
            std::fs::create_dir(&repo).unwrap();
            git(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("a.txt"), "one\n").unwrap();
            std::fs::write(repo.join("b.txt"), "one\n").unwrap();
            git(&repo, &["add", "."]);
            let commit = [
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "init",
            ];
            git(&repo, &commit);
            git(&repo, &["switch", "-qc", "mine"]);
            std::fs::write(repo.join("a.txt"), "being edited\n").unwrap();
            std::fs::write(repo.join("b.txt"), "staged\n").unwrap();
            git(&repo, &["add", "b.txt"]);
            repos.push(repo.canonicalize().unwrap());
        }
        let before: Vec<_> = repos.iter().map(|repo| copy_of(repo)).collect();
        let mut set = PrSet::new("github:acme/api #42", "Share the session", repos.clone());
        set.start().await.unwrap();
        set.start().await.unwrap();
        let after: Vec<_> = repos.iter().map(|repo| copy_of(repo)).collect();
        assert_eq!(before, after);
        for member in set.members() {
            assert_ne!(member.workdir(), member.repo());
            assert_eq!(
                git(member.workdir(), &["branch", "--show-current"]),
                "tmrw/42\n"
            );
        }
    }

    #[test]
    fn an_idle_session_delivers_its_set_and_a_working_one_does_not() {
        use super::super::jobs::JobState;
        assert!(!busy(JobState::Idle));
        assert!(!busy(JobState::Exited));
        assert!(busy(JobState::Working));
        assert!(busy(JobState::Waiting));
    }

    #[test]
    fn the_repositories_are_chosen_among_the_group_until_the_work_starts() {
        let dir = tempfile::tempdir().unwrap();
        let sets = PrSets::new(dir.path());
        let group: Vec<PathBuf> = ["api", "web"].map(|n| PathBuf::from("/w").join(n)).to_vec();
        let ticket = "github:acme/api #42";
        let stray = vec![PathBuf::from("/elsewhere")];
        assert!(sets.choose(ticket, "t", &group, stray).is_err());
        sets.choose(ticket, "t", &group, vec![group[1].clone()])
            .unwrap();
        assert_eq!(sets.get(ticket).unwrap().members().len(), 1);
        sets.choose(ticket, "t", &group, Vec::new()).unwrap();
        assert!(sets.get(ticket).is_none());
        let mut set = PrSet::new(ticket, "t", group.clone());
        set.worked_by("s1");
        sets.put(&set);
        assert!(sets.choose(ticket, "t", &group, Vec::new()).is_err());
    }

    #[test]
    fn the_sets_are_kept_by_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let sets = PrSets::new(dir.path());
        assert!(sets.get("github:acme/api #42").is_none());
        let mut set = set();
        set.worked_by("s1");
        sets.put(&set);
        assert_eq!(sets.get("github:acme/api #42"), Some(set));
    }
}
