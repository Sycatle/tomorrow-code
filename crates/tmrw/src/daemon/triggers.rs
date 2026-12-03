//! The event triggers of a project (`.tmrw/triggers.json`): a file that changes (inotify, with
//! patterns and a debounce), a GitHub event (polled every minute, only for the repositories that
//! have a trigger), a local POST on the daemon's socket with the token of the trigger. Each one
//! sends a [`Firing`] that the scheduler of the project runs as a `Routine` node, with the reason
//! `file`, `github`, `webhook` or `api`. No port is opened.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use globset::{Glob, GlobSet, GlobSetBuilder};
use notify::{RecursiveMode, Watcher};
use serde::Deserialize;
use tmrw_work::GithubEvents;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until};

const FILE: &str = ".tmrw/triggers.json";
const GITHUB_POLL: Duration = Duration::from_secs(60);
const RELOAD: Duration = Duration::from_secs(60);
const DEFAULT_DEBOUNCE_MS: u64 = 500;

/// A trigger that went off: the routine runs `prompt`, journaled with `reason`.
#[derive(Debug)]
pub(super) struct Firing {
    pub(super) id: String,
    pub(super) prompt: String,
    pub(super) reason: &'static str,
}

#[derive(Debug, Clone, Deserialize)]
struct Trigger {
    id: String,
    prompt: String,
    #[serde(flatten)]
    on: On,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
enum On {
    File {
        patterns: Vec<String>,
        #[serde(default)]
        debounce_ms: Option<u64>,
    },
    Github {
        repo: String,
        event: String,
    },
    Webhook {
        token: String,
    },
}

/// The triggers of one project.
#[derive(Debug, Clone)]
pub(super) struct Triggers {
    root: PathBuf,
    tx: UnboundedSender<Firing>,
}

impl Triggers {
    pub(super) fn new(root: PathBuf) -> (Self, UnboundedReceiver<Firing>) {
        let (tx, rx) = unbounded_channel();
        (Self { root, tx }, rx)
    }

    /// The triggers of the file as (id, JSON body), for the journal.
    pub(super) fn entries(root: &Path) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(root.join(FILE)).unwrap_or_default();
        let triggers: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap_or_default();
        triggers
            .into_iter()
            .filter_map(|trigger| Some((trigger["id"].as_str()?.to_owned(), trigger.to_string())))
            .collect()
    }

    fn read(root: &Path) -> (String, Vec<Trigger>) {
        let text = std::fs::read_to_string(root.join(FILE)).unwrap_or_default();
        let triggers = serde_json::from_str(&text).unwrap_or_default();
        (text, triggers)
    }

    /// A POST for the webhook trigger `id`: fires it when the token is the trigger's own.
    pub(super) fn webhook(
        &self,
        id: &str,
        token: &str,
        payload: Option<&str>,
        api: bool,
    ) -> Result<(), String> {
        let (_, triggers) = Self::read(&self.root);
        let trigger = triggers
            .into_iter()
            .find(|trigger| trigger.id == id)
            .ok_or_else(|| format!("no trigger {id}"))?;
        match &trigger.on {
            On::Webhook { token: own } if own == token => {}
            _ => return Err("wrong token".to_owned()),
        }
        let mut prompt = trigger.prompt;
        if let Some(payload) = payload {
            prompt.push_str("\n\nPayload received:\n");
            prompt.push_str(payload);
        }
        self.send(trigger.id, prompt, if api { "api" } else { "webhook" });
        Ok(())
    }

    fn send(&self, id: String, prompt: String, reason: &'static str) {
        let _ = self.tx.send(Firing { id, prompt, reason });
    }

    /// Watches the files and the repositories of the triggers, and reads the file again when it
    /// changes.
    pub(super) async fn run(self) {
        let mut seen = String::new();
        let mut tasks: Vec<JoinHandle<()>> = Vec::new();
        loop {
            let (text, triggers) = Self::read(&self.root);
            if text != seen {
                for task in tasks.drain(..) {
                    task.abort();
                }
                tasks = self.start(&triggers);
                seen = text;
            }
            sleep(RELOAD).await;
        }
    }

    fn start(&self, triggers: &[Trigger]) -> Vec<JoinHandle<()>> {
        let mut tasks = Vec::new();
        let files: Vec<&Trigger> = triggers
            .iter()
            .filter(|trigger| matches!(trigger.on, On::File { .. }))
            .collect();
        if !files.is_empty() {
            tasks.push(tokio::spawn(
                self.clone().files(files.into_iter().cloned().collect()),
            ));
        }
        let repos: HashSet<&str> = triggers
            .iter()
            .filter_map(|trigger| match &trigger.on {
                On::Github { repo, .. } => Some(repo.as_str()),
                _ => None,
            })
            .collect();
        for repo in repos {
            let mine = triggers
                .iter()
                .filter(|trigger| matches!(&trigger.on, On::Github { repo: r, .. } if r == repo))
                .cloned()
                .collect();
            tasks.push(tokio::spawn(self.clone().github(repo.to_owned(), mine)));
        }
        tasks
    }

    async fn github(self, repo: String, triggers: Vec<Trigger>) {
        let mut events = GithubEvents::new(repo.clone());
        loop {
            if let Ok(found) = events.poll().await {
                for event in found {
                    for trigger in &triggers {
                        if matches!(&trigger.on, On::Github { event: asked, .. } if asked == event.kind())
                        {
                            let prompt = format!(
                                "{}\n\nGitHub event on {repo}: {} #{}",
                                trigger.prompt,
                                event.kind(),
                                event.number()
                            );
                            self.send(trigger.id.clone(), prompt, "github");
                        }
                    }
                }
            }
            sleep(GITHUB_POLL).await;
        }
    }

    async fn files(self, triggers: Vec<Trigger>) {
        let mut rules = Vec::new();
        for trigger in &triggers {
            let On::File {
                patterns,
                debounce_ms,
            } = &trigger.on
            else {
                continue;
            };
            let mut set = GlobSetBuilder::new();
            for pattern in patterns {
                if let Ok(glob) = Glob::new(pattern) {
                    set.add(glob);
                }
            }
            if let Ok(set) = set.build() {
                let wait = Duration::from_millis(debounce_ms.unwrap_or(DEFAULT_DEBOUNCE_MS));
                rules.push((trigger, set, wait));
            }
        }
        let (tx, mut changes) = unbounded_channel::<PathBuf>();
        let Ok(mut watcher) = notify::recommended_watcher(move |event: notify::Result<_>| {
            if let Ok(event) = event {
                let event: notify::Event = event;
                for path in event.paths {
                    let _ = tx.send(path);
                }
            }
        }) else {
            return;
        };
        if watcher.watch(&self.root, RecursiveMode::Recursive).is_err() {
            return;
        }
        let mut pending: HashMap<usize, (Instant, BTreeSet<String>)> = HashMap::new();
        loop {
            let next = pending.values().map(|(at, _)| *at).min();
            tokio::select! {
                path = changes.recv() => {
                    let Some(path) = path else { return };
                    let Ok(relative) = path.strip_prefix(&self.root) else { continue };
                    if relative.starts_with(".git") || relative.starts_with("target") {
                        continue;
                    }
                    for (index, (_, set, wait)) in rules.iter().enumerate() {
                        if matches_any(set, relative) {
                            let entry = pending
                                .entry(index)
                                .or_insert_with(|| (Instant::now(), BTreeSet::new()));
                            entry.0 = Instant::now() + *wait;
                            entry.1.insert(relative.display().to_string());
                        }
                    }
                }
                () = async { sleep_until(next.unwrap_or_else(Instant::now)).await }, if next.is_some() => {
                    let now = Instant::now();
                    let due: Vec<usize> = pending
                        .iter()
                        .filter(|(_, (at, _))| *at <= now)
                        .map(|(index, _)| *index)
                        .collect();
                    for index in due {
                        if let Some((_, files)) = pending.remove(&index) {
                            let trigger = rules[index].0;
                            let list = files.into_iter().collect::<Vec<_>>().join("\n");
                            let prompt = format!("{}\n\nFiles changed:\n{list}", trigger.prompt);
                            self.send(trigger.id.clone(), prompt, "file");
                        }
                    }
                }
            }
        }
    }
}

fn matches_any(set: &GlobSet, path: &Path) -> bool {
    set.is_match(path)
}
