//! The host of `tmrw agents`: the sessions of the daemon behind the full-screen view.

use std::time::{SystemTime, UNIX_EPOCH};

use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tmrw_schedule::{Jitter, Scheduler};
use tmrw_tui::{AgentCard, AgentsAction, AgentsHost, PlannedCard};

use super::jobs::{Launch, short};
use super::sessions::{AgentsArgs, TargetArgs, call, collect, ensure};
use super::{DaemonPaths, protocol};

struct Host<'a> {
    paths: &'a DaemonPaths,
    dirs: &'a tmrw_config::Dirs,
    args: AgentsArgs,
}

impl Host<'_> {
    fn scheduler(&self) -> Scheduler {
        let project = self
            .args
            .cwd
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        Scheduler::new("agents", &project, TimeZone::system(), Jitter::default())
    }

    /// A routine call to the daemon, which owns the routines of the project.
    async fn routine(&self, op: &str, id: &str) -> Result<Value, String> {
        let root = self
            .args
            .cwd
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        call(
            self.paths,
            protocol::ROUTINE,
            json!({ "op": op, "id": id, "root": root }),
        )
        .await
    }

    async fn start(&self, prompt: String) -> Result<String, String> {
        if self.paths.host().is_some() {
            return Err("Starting a session on a remote host is not available here".to_owned());
        }
        let mut client = ensure(self.paths).await?;
        let cwd = self
            .args
            .cwd
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let launch = Launch {
            id: crate::session::uuid(),
            name: None,
            cwd,
            exe: std::env::current_exe().map_err(|error| error.to_string())?,
            args: self.args.worker_options(),
            prompt: Some(prompt),
            env: std::env::vars()
                .filter(|(name, _)| name != "TMRW_JOB_ID")
                .collect(),
            resume_from: None,
        };
        let card = client
            .call(protocol::JOB_SPAWN, json!(launch))
            .await
            .map_err(|error| error.to_string())?;
        Ok(format!(
            "Started {}",
            short(card["id"].as_str().unwrap_or_default())
        ))
    }
}

impl AgentsHost for Host<'_> {
    fn remote(&self) -> Option<String> {
        self.paths.host().map(str::to_owned)
    }

    async fn list(&mut self) -> Vec<AgentCard> {
        collect(self.paths, self.dirs, &self.args)
            .await
            .iter()
            .map(|card| AgentCard {
                id: card["id"].as_str().unwrap_or_default().to_owned(),
                name: card["name"].as_str().unwrap_or_default().to_owned(),
                cwd: card["cwd"].as_str().unwrap_or_default().to_owned(),
                state: card["state"].as_str().unwrap_or_default().to_owned(),
                waiting_for: card["waiting_for"].as_str().map(str::to_owned),
                updated: card["updated"].as_u64().unwrap_or(0),
            })
            .collect()
    }

    async fn planned(&mut self) -> Vec<PlannedCard> {
        let scheduler = self.scheduler();
        let Ok(jobs) = scheduler.list() else {
            return Vec::new();
        };
        let paused: Vec<String> = match self.routine("list", "").await {
            Ok(Value::Array(listed)) => listed
                .iter()
                .filter(|routine| routine["paused"] == true)
                .filter_map(|routine| routine["id"].as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        };
        let zone = TimeZone::system();
        jobs.iter()
            .map(|job| PlannedCard {
                paused: paused.iter().any(|id| id == job.id()),
                id: job.id().to_owned(),
                label: job.prompt().lines().next().unwrap_or_default().to_owned(),
                cron: job.cron().human(),
                next: job
                    .next_fire(&zone, scheduler.jitter())
                    .and_then(|ms| u64::try_from(ms / 1000).ok()),
            })
            .collect()
    }

    async fn preview(&mut self, id: &str) -> String {
        call(self.paths, protocol::JOB_LOGS, json!({ "target": id }))
            .await
            .ok()
            .and_then(|result| result["text"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    async fn act(&mut self, action: AgentsAction) -> String {
        let done = |result: Result<Value, String>, text: String| match result {
            Ok(_) => text,
            Err(message) => message,
        };
        match action {
            AgentsAction::Attach(id) => {
                let code = super::attach::run(
                    self.paths,
                    TargetArgs {
                        target: id,
                        remote: None,
                    },
                    &mut std::io::sink(),
                    &mut std::io::sink(),
                )
                .await;
                if code == 0 {
                    String::new()
                } else {
                    "Could not attach to this session".to_owned()
                }
            }
            AgentsAction::Reply(id, text) => done(
                call(
                    self.paths,
                    protocol::JOB_REPLY,
                    json!({ "target": id, "text": text }),
                )
                .await,
                format!("Sent to {}", short(&id)),
            ),
            AgentsAction::New(prompt) => self.start(prompt).await.unwrap_or_else(|message| message),
            AgentsAction::Stop(id) => done(
                call(self.paths, protocol::JOB_STOP, json!({ "target": id })).await,
                format!("Stopped {}", short(&id)),
            ),
            AgentsAction::RunRoutine(id) => done(
                self.routine("run", &id).await,
                format!("Started routine {id}"),
            ),
            AgentsAction::RemoveRoutine(id) => done(
                self.routine("rm", &id).await,
                format!("Removed routine {id}"),
            ),
            AgentsAction::PauseRoutine(id, paused) => done(
                self.routine(if paused { "pause" } else { "resume" }, &id)
                    .await,
                format!("{} routine {id}", if paused { "Paused" } else { "Resumed" }),
            ),
            AgentsAction::Remove(id) => done(
                call(self.paths, protocol::JOB_RM, json!({ "target": id })).await,
                format!("Removed {}", short(&id)),
            ),
        }
    }
}

/// Opens the view of the sessions until the person quits.
pub(super) async fn run(paths: &DaemonPaths, dirs: &tmrw_config::Dirs, args: AgentsArgs) -> i32 {
    let mut host = Host { paths, dirs, args };
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    };
    match tmrw_tui::run_agents(&mut host, tmrw_tui::Theme::default(), now).await {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("Error: {error}");
            1
        }
    }
}
