//! The scheduler in the daemon (decision D1): the scheduler of a session, hosted here for each
//! project the daemon watches. A job that comes due becomes a `Routine` node of the task graph,
//! runs in a background session and files its run in the journal. A fire missed while the machine
//! slept or the daemon was down is caught up once and journaled with the reason `catch_up`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tmrw_schedule::{Fire, Jitter, LoopTicks, Scheduler};
use tmrw_store::{NewNode, NodeId, NodeKind, RoutineLog, Subject, TaskGraph, TaskRun};
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::jobs::{JobState, Jobs, Launch};
use super::triggers::Triggers;

/// What an idle project waits at most before it reads its tasks file again.
const IDLE_POLL: Duration = Duration::from_secs(300);
/// How often a run in flight is looked at.
const RUN_POLL: Duration = Duration::from_secs(5);
/// A fire later than this was missed.
const LATE_MS: i64 = 60_000;
/// The gap between the wall clock and the monotonic one that says the machine slept.
const WAKE_GAP_MS: i64 = 5_000;

#[derive(Debug)]
pub(super) struct Routines {
    journal: Option<PathBuf>,
    jobs: Arc<Jobs>,
    projects: Mutex<HashMap<PathBuf, Project>>,
}

/// What hosts a project: its task, and the triggers it answers a webhook with.
#[derive(Debug)]
struct Project {
    task: JoinHandle<()>,
    triggers: Triggers,
}

impl Routines {
    pub(super) fn new(journal: Option<PathBuf>, jobs: Arc<Jobs>) -> Arc<Self> {
        Arc::new(Self {
            journal,
            jobs,
            projects: Mutex::new(HashMap::new()),
        })
    }

    /// Hosts the scheduler of the project at `root`, once.
    pub(super) fn watch(self: &Arc<Self>, root: PathBuf) {
        let Some(journal) = self.journal.clone() else {
            return;
        };
        let mut projects = self.lock();
        if projects.contains_key(&root) {
            return;
        }
        let stored = RoutineLog::open(&journal)
            .and_then(|log| log.current(&root.to_string_lossy(), Subject::Trigger))
            .unwrap_or_default();
        for (id, body) in Triggers::entries(&root) {
            if !stored
                .iter()
                .any(|entry| entry.id == id && entry.body == body)
            {
                self.store(&root, |log, project| {
                    log.put(project, Subject::Trigger, &id, &body)
                });
            }
        }
        let (triggers, mut firings) = Triggers::new(root.clone());
        let jobs = self.jobs.clone();
        let (host, events) = (jobs.clone(), triggers.clone());
        let at = root.clone();
        let task = tokio::spawn(async move {
            let consume = async {
                let mut ticks = LoopTicks::default();
                while let Some(firing) = firings.recv().await {
                    let fire = Fire {
                        id: firing.id,
                        prompt: firing.prompt,
                        last: false,
                        wakeup: false,
                    };
                    let _ = Self::run(&jobs, &journal, &at, &mut ticks, fire, firing.reason);
                }
            };
            tokio::join!(
                Self::host(host, journal.clone(), at.clone()),
                events.run(),
                consume
            );
        });
        projects.insert(root, Project { task, triggers });
    }

    /// The routines of the watched projects, as the web client shows them.
    pub(super) fn listing(&self) -> Vec<tmrw_web_types::Routine> {
        let zone = TimeZone::system();
        let jitter = Jitter::default();
        let mut roots: Vec<PathBuf> = self.lock().keys().cloned().collect();
        roots.sort();
        let mut routines = Vec::new();
        for root in roots {
            let paused = self.paused(&root);
            let mut scheduler = Scheduler::new("remote", &root, zone.clone(), jitter.clone());
            let Ok(jobs) = scheduler.list() else { continue };
            routines.extend(jobs.iter().map(|job| {
                let paused = paused.iter().any(|id| id == job.id());
                tmrw_web_types::Routine {
                    id: job.id().to_owned(),
                    project: root.display().to_string(),
                    cron: job.cron().human(),
                    prompt: job.prompt().to_owned(),
                    recurring: job.recurring(),
                    paused,
                    next_fire: job
                        .next_fire(&zone, &jitter)
                        .filter(|_| !paused)
                        .map(|at| at / 1000),
                    runs: Vec::new(),
                }
            }));
        }
        routines
    }

    /// `op` (run, pause, resume or rm) on the routine `id`, in the watched project that has it.
    pub(super) fn act(self: &Arc<Self>, id: &str, op: &str) -> Result<(), String> {
        let routine = self
            .listing()
            .into_iter()
            .find(|routine| routine.id == id)
            .ok_or_else(|| format!("no routine {id}"))?;
        self.manage(&json!({ "root": routine.project, "op": op, "id": id }))
            .map(drop)
    }

    /// A routine call from a client of another host: `op` is add, list, rm or run, on the routines
    /// of the project at `root`. The daemon hosts that project afterwards.
    pub(super) fn manage(self: &Arc<Self>, params: &Value) -> Result<Value, String> {
        let text = |key: &str| params[key].as_str();
        let root = match text("root").ok_or("routine needs a root")? {
            "~" => std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or("no home")?,
            root => PathBuf::from(root),
        };
        let mut scheduler = Scheduler::new("remote", &root, TimeZone::system(), Jitter::default());
        let refuse = |refusal: tmrw_schedule::Refusal| refusal.message();
        let id = text("id").ok_or("routine needs an id");
        let answer = match text("op") {
            Some("add") => {
                let cron = text("cron").ok_or("add needs a cron")?;
                let prompt = text("prompt").ok_or("add needs a prompt")?;
                let recurring = params["recurring"].as_bool().unwrap_or(true);
                let job = scheduler
                    .create(cron, prompt, recurring, true)
                    .map_err(refuse)?;
                self.store(&root, |log, project| {
                    log.put(
                        project,
                        Subject::Routine,
                        job.id(),
                        &json!({ "cron": cron, "prompt": prompt, "recurring": recurring })
                            .to_string(),
                    )
                });
                json!({ "id": job.id(), "cron": job.cron().human() })
            }
            Some("list") => {
                let paused = self.paused(&root);
                Value::Array(
                    scheduler
                        .list()
                        .map_err(refuse)?
                        .iter()
                        .map(|job| {
                            json!({
                                "id": job.id(),
                                "cron": job.cron().human(),
                                "recurring": job.recurring(),
                                "prompt": job.prompt(),
                                "paused": paused.iter().any(|id| id == job.id()),
                            })
                        })
                        .collect(),
                )
            }
            Some("rm") => {
                let id = id?;
                scheduler.delete(id).map_err(refuse)?;
                self.store(&root, |log, project| {
                    log.remove(project, Subject::Routine, id)
                });
                json!({})
            }
            Some(op @ ("pause" | "resume")) => {
                let id = id?;
                scheduler
                    .list()
                    .map_err(refuse)?
                    .iter()
                    .find(|job| job.id() == id)
                    .ok_or_else(|| format!("no routine {id}"))?;
                let paused = op == "pause";
                self.store(&root, |log, project| {
                    log.put(project, Subject::Routine, id, "{}")?;
                    log.pause(project, Subject::Routine, id, paused)
                });
                json!({})
            }
            Some("history") => {
                let id = id?;
                let journal = self.journal.as_ref().ok_or("no journal")?;
                let graph = TaskGraph::open(journal).map_err(|error| error.to_string())?;
                let mark = format!("routine:{id}");
                let runs: Vec<Value> = graph
                    .nodes()
                    .filter(|node| node.kind == NodeKind::Routine)
                    .flat_map(|node| graph.runs(node.id).unwrap_or_default())
                    .filter(|run| run.proofs.contains(&mark))
                    .map(|run| {
                        json!({
                            "session": run.session_id,
                            "issue": run.issue,
                            "proofs": run.proofs,
                        })
                    })
                    .collect();
                Value::Array(runs)
            }
            Some("run") => {
                let id = id?;
                let jobs = scheduler.list().map_err(refuse)?;
                let job = jobs
                    .iter()
                    .find(|job| job.id() == id)
                    .ok_or_else(|| format!("no routine {id}"))?;
                let journal = self.journal.as_ref().ok_or("no journal")?;
                let fire = Fire {
                    id: id.to_owned(),
                    prompt: job.prompt().to_owned(),
                    last: false,
                    wakeup: false,
                };
                Self::run(
                    &self.jobs,
                    journal,
                    &root,
                    &mut LoopTicks::default(),
                    fire,
                    "manual",
                )?;
                json!({})
            }
            _ => {
                return Err(
                    "routine: op is add, list, rm, run, pause, resume or history".to_owned(),
                );
            }
        };
        self.watch(root);
        Ok(answer)
    }

    /// A POST on the socket for a webhook trigger of the project at `root`.
    pub(super) fn webhook(
        &self,
        root: &Path,
        id: &str,
        token: &str,
        payload: Option<&str>,
        api: bool,
    ) -> Result<(), String> {
        let triggers = self
            .lock()
            .get(root)
            .map(|project| project.triggers.clone())
            .ok_or_else(|| "project not watched".to_owned())?;
        triggers.webhook(id, token, payload, api)
    }

    /// Looks again at the runs a cut left running: the session was resumed by the jobs.
    pub(super) fn resume(self: &Arc<Self>) {
        let Some(journal) = &self.journal else { return };
        let Ok(graph) = TaskGraph::open(journal) else {
            return;
        };
        for node in graph.running() {
            if let (NodeKind::Routine, Some(session)) = (node.kind, node.session_id.clone()) {
                tokio::spawn(Self::follow(
                    self.jobs.clone(),
                    journal.clone(),
                    node.id,
                    session,
                    "resumed".to_owned(),
                    String::new(),
                ));
            }
        }
    }

    pub(super) fn shutdown(&self) {
        for (_, project) in self.lock().drain() {
            project.task.abort();
        }
    }

    /// Writes to the routine log of the journal; a journal that cannot be written loses the
    /// history, not the routine.
    fn store(
        &self,
        root: &Path,
        write: impl FnOnce(&RoutineLog, &str) -> Result<(), tmrw_store::Error>,
    ) {
        if let Some(log) = self
            .journal
            .as_ref()
            .and_then(|path| RoutineLog::open(path).ok())
        {
            let _ = write(&log, &root.to_string_lossy());
        }
    }

    /// The routines of the project that are paused.
    fn paused(&self, root: &Path) -> Vec<String> {
        Self::paused_in(self.journal.as_deref(), root)
    }

    fn paused_in(journal: Option<&Path>, root: &Path) -> Vec<String> {
        journal
            .and_then(|path| RoutineLog::open(path).ok())
            .and_then(|log| log.current(&root.to_string_lossy(), Subject::Routine).ok())
            .map(|stored| {
                stored
                    .into_iter()
                    .filter(|entry| entry.paused)
                    .map(|entry| entry.id)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Project>> {
        self.projects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn host(jobs: Arc<Jobs>, journal: PathBuf, root: PathBuf) {
        let mut scheduler = Scheduler::new("daemon", &root, TimeZone::system(), Jitter::default());
        let changed = scheduler.changed();
        let mut ticks = LoopTicks::default();
        loop {
            let planned = scheduler.next_fire();
            let (wall, mono) = (now_ms(), Instant::now());
            match planned {
                Some(at) if at > wall => {
                    let wait = Duration::from_millis(u64::try_from(at - wall).unwrap_or(0));
                    tokio::select! {
                        () = sleep(wait) => {}
                        () = changed.notified() => continue,
                    }
                }
                Some(_) => {}
                None => {
                    tokio::select! {
                        () = sleep(IDLE_POLL) => {}
                        () = changed.notified() => {}
                    }
                    continue;
                }
            }
            let now = now_ms();
            let slept =
                (now - wall) - i64::try_from(mono.elapsed().as_millis()).unwrap_or(0) > WAKE_GAP_MS;
            let late = planned.is_some_and(|at| now - at > LATE_MS);
            let reason = if slept || late {
                "catch_up"
            } else {
                "scheduled"
            };
            let paused = Self::paused_in(Some(&journal), &root);
            for fire in scheduler.due(now) {
                if paused.contains(&fire.id) {
                    continue;
                }
                let _ = Self::run(&jobs, &journal, &root, &mut ticks, fire, reason);
            }
        }
    }

    /// Files the fire as a node, starts its session and follows it to its end.
    fn run(
        jobs: &Arc<Jobs>,
        journal: &Path,
        root: &Path,
        ticks: &mut LoopTicks,
        fire: Fire,
        reason: &str,
    ) -> Result<(), String> {
        let mut prompt = ticks.expand(&fire.prompt, root, None);
        if fire.last {
            prompt.push_str("\n\n(This recurring task has expired: this is its last run.)");
        }
        let title = prompt
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect();
        let mut graph = TaskGraph::open(journal).map_err(|error| error.to_string())?;
        let node = graph
            .add(NewNode {
                kind: NodeKind::Routine,
                title,
                ticket: None,
                depends_on: Vec::new(),
                worktree: None,
                branch: None,
            })
            .map_err(|error| error.to_string())?;
        let session = crate::session::uuid();
        let launch = Launch {
            id: session.clone(),
            name: Some(format!("routine {}", fire.id)),
            cwd: root.to_owned(),
            exe: std::env::current_exe().unwrap_or_default(),
            args: Vec::new(),
            prompt: Some(prompt),
            env: std::env::vars()
                .filter(|(name, _)| name != "TMRW_JOB_ID")
                .collect(),
            resume_from: None,
        };
        if let Err(error) = jobs.spawn(launch) {
            let _ = graph.finish(
                node,
                false,
                run(node, &session, "refused", reason, &fire.id),
            );
            return Err(error.message().to_owned());
        }
        graph
            .start(node, &session, None, None)
            .map_err(|error| error.to_string())?;
        tokio::spawn(Self::follow(
            jobs.clone(),
            journal.to_owned(),
            node,
            session,
            reason.to_owned(),
            fire.id,
        ));
        Ok(())
    }

    /// Waits for the session to rest or exit, then files the run.
    async fn follow(
        jobs: Arc<Jobs>,
        journal: PathBuf,
        node: NodeId,
        session: String,
        reason: String,
        routine: String,
    ) {
        let issue = loop {
            sleep(RUN_POLL).await;
            match jobs.list().iter().find(|card| card.id == session) {
                None => break "lost",
                Some(card) => match card.state {
                    JobState::Idle => break "ok",
                    JobState::Exited => break "failed",
                    _ => {}
                },
            }
        };
        if let Ok(mut graph) = TaskGraph::open(journal) {
            let _ = graph.finish(
                node,
                issue == "ok",
                run(node, &session, issue, &reason, &routine),
            );
        }
    }
}

fn run(node: NodeId, session: &str, issue: &str, reason: &str, routine: &str) -> TaskRun {
    TaskRun {
        node,
        session_id: session.to_owned(),
        issue: issue.to_owned(),
        cost_micro_usd: None,
        proofs: vec![format!("reason:{reason}"), format!("routine:{routine}")],
    }
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}
