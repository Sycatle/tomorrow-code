//! The state a session pushes to the person (decision « État poussé », 2026-12-06): what was done
//! since the last state, with its proof when one is known, what runs now, what comes next and
//! when the plan should end. It is told at the end of each step of the plan and of each turn, as
//! soon as something blocks (a question, a permission, a failure), and at most every
//! `progress.interval` of autonomous work.
//!
//! [`ProgressWatch`] reads the events of the session as they leave it; [`relay`] puts it between
//! the session and its host, and wakes it on the tokio clock, which a test can pause.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::{Event, Inbox, InboxKind, Parked, PlanStep, SessionId, StepState};

/// How often autonomous work reports itself when nothing else made it report.
pub const PROGRESS_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// Why a state was pushed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressTrigger {
    /// A step of the plan was done.
    Step,
    /// A turn ended: the batch the person asked for is over.
    Turn,
    /// The model asks the person a question.
    Question,
    /// A call waits for a permission.
    Permission,
    /// The turn failed.
    Failure,
    /// `progress.interval` of autonomous work passed without another state.
    Interval,
}

impl ProgressTrigger {
    /// Whether the person is what the session waits for.
    pub fn blocks(self) -> bool {
        matches!(self, Self::Question | Self::Permission | Self::Failure)
    }
}

/// An element done since the previous state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneItem {
    text: String,
    /// What shows it done: a commit, a command that passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proof: Option<String>,
}

impl DoneItem {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn proof(&self) -> Option<&str> {
        self.proof.as_deref()
    }

    /// Claimed done with nothing to prove it: shown "not verified".
    pub fn unverified(&self) -> bool {
        self.proof.is_none()
    }
}

/// The state of a session and its subagents, in three lines and a gauge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    trigger: ProgressTrigger,
    done: Vec<DoneItem>,
    /// What each active agent does, in human words; the session's own step when none runs.
    doing: Vec<String>,
    /// Subagents running now.
    agents: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<String>,
    /// Steps of the plan done, of `total`.
    finished: u32,
    total: u32,
    /// Seconds left: the mean time of the steps done times the steps left; `None` before a
    /// step was timed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    eta_secs: Option<u64>,
    /// Questions and permissions that wait for the person.
    waiting: u32,
    /// What waits is a question rather than a permission.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    question: bool,
}

impl Progress {
    pub fn trigger(&self) -> ProgressTrigger {
        self.trigger
    }

    pub fn done(&self) -> &[DoneItem] {
        &self.done
    }

    pub fn doing(&self) -> &[String] {
        &self.doing
    }

    pub fn agents(&self) -> u32 {
        self.agents
    }

    pub fn next(&self) -> Option<&str> {
        self.next.as_deref()
    }

    pub fn finished(&self) -> u32 {
        self.finished
    }

    pub fn total(&self) -> u32 {
        self.total
    }

    pub fn eta_secs(&self) -> Option<u64> {
        self.eta_secs
    }

    pub fn waiting(&self) -> u32 {
        self.waiting
    }

    /// Whether what waits is a question.
    pub fn asks(&self) -> bool {
        self.question
    }

    /// The fixed line of hosts, without its waiting part: `3 agents · 2/5 · ETA 25 min`.
    pub fn gauge(&self, french: bool) -> String {
        let mut parts = Vec::new();
        if self.agents > 0 {
            let noun = match (french, self.agents) {
                (_, 1) => "agent",
                _ => "agents",
            };
            parts.push(format!("{} {noun}", self.agents));
        }
        if self.total > 0 {
            parts.push(format!("{}/{}", self.finished, self.total));
        }
        if let Some(eta) = self.eta_secs {
            parts.push(format!("ETA {} min", eta.div_ceil(60).max(1)));
        }
        parts.join(" · ")
    }

    /// What waits for the person: `rien n'attend`, `1 question attend`, `2 permissions attendent`.
    pub fn waits(&self, french: bool) -> String {
        let n = self.waiting;
        let what = if self.question {
            "question"
        } else {
            "permission"
        };
        match (french, n) {
            (true, 0) => "rien n'attend".into(),
            (false, 0) => "nothing waits".into(),
            (true, 1) => format!("1 {what} attend"),
            (true, _) => format!("{n} {what}s attendent"),
            (false, 1) => format!("1 {what} waits"),
            (false, _) => format!("{n} {what}s wait"),
        }
    }
}

impl Progress {
    /// The three lines in one, for a notification: `Fait : a · En cours : b · Suivant : c`.
    pub fn summary(&self, french: bool) -> String {
        let words = |fr: &'static str, en: &'static str| if french { fr } else { en };
        let none = words("rien", "nothing");
        let done: Vec<String> = self
            .done
            .iter()
            .map(|item| match &item.proof {
                Some(proof) => format!("{} ({proof})", item.text),
                None => format!("{} ({})", item.text, words("non vérifié", "not verified")),
            })
            .collect();
        let or_none = |text: String| {
            if text.is_empty() {
                none.to_owned()
            } else {
                text
            }
        };
        format!(
            "{} {} · {} {} · {} {}",
            words("Fait :", "Done:"),
            or_none(done.join(", ")),
            words("En cours :", "Running:"),
            or_none(self.doing.join(", ")),
            words("Suivant :", "Next:"),
            or_none(self.next.clone().unwrap_or_default()),
        )
    }
}

/// Where each pushed state goes besides the host's events: the hook of other channels (Web Push).
pub trait ProgressListener: Send + Sync {
    fn pushed(&self, session: &SessionId, progress: &Progress);
}

/// Sends each state of an unattended session to the inbox as a notice, which the daemon relays
/// to its channels and webhooks.
pub(crate) struct InboxProgress {
    pub(crate) inbox: Inbox,
    pub(crate) project: String,
}

impl ProgressListener for InboxProgress {
    fn pushed(&self, session: &SessionId, progress: &Progress) {
        let parked = Parked {
            session: session.clone(),
            project: self.project.clone(),
            kind: InboxKind::Notice,
            question: serde_json::json!({
                "notice": progress.summary(false),
                "progress": progress,
            }),
            recommendation: None,
            reversible: false,
        };
        let inbox = self.inbox.clone();
        tokio::spawn(async move {
            let _ = inbox.park(parked).await;
        });
    }
}

/// Reads the events of a session and says when to push its state.
pub(crate) struct ProgressWatch {
    interval: Duration,
    /// When the last state was pushed, or the autonomous work began.
    last: Instant,
    /// A turn runs.
    working: bool,
    steps: Vec<PlanStep>,
    /// Done since the last state.
    fresh: Vec<DoneItem>,
    /// The last proof seen, for the elements done after it.
    proof: Option<String>,
    /// The Bash commands that run, by call id.
    commands: BTreeMap<String, String>,
    /// The delegations that run, by call id, with their description.
    delegations: BTreeMap<String, String>,
    /// What each subagent does, by its id.
    activity: BTreeMap<String, String>,
    /// The questions that wait, by call id.
    questions: BTreeMap<String, ()>,
    /// The permissions that wait: request id, and the call that asks.
    permissions: BTreeMap<String, Option<String>>,
}

impl ProgressWatch {
    pub(crate) fn new(interval: Duration, now: Instant) -> Self {
        Self {
            interval,
            last: now,
            working: false,
            steps: Vec::new(),
            fresh: Vec::new(),
            proof: None,
            commands: BTreeMap::new(),
            delegations: BTreeMap::new(),
            activity: BTreeMap::new(),
            questions: BTreeMap::new(),
            permissions: BTreeMap::new(),
        }
    }

    /// When the interval would push a state, while work runs.
    pub(crate) fn due(&self) -> Option<Instant> {
        self.working.then_some(self.last + self.interval)
    }

    /// The state to push after `event`, when it is a trigger.
    pub(crate) fn observe(&mut self, event: &Event, now: Instant) -> Option<Progress> {
        let trigger = match event {
            Event::TurnStarted { .. } => {
                if !self.working {
                    self.working = true;
                    self.last = now;
                }
                None
            }
            Event::Plan { steps, .. } => self.planned(steps),
            Event::ToolCall {
                id, name, input, ..
            } => {
                match name.as_str() {
                    "Bash" => {
                        if let Some(command) = input.get("command").and_then(|c| c.as_str()) {
                            self.commands.insert(id.clone(), command.to_owned());
                        }
                    }
                    "Task" | "Agent" => {
                        let title = input
                            .get("description")
                            .and_then(|d| d.as_str())
                            .unwrap_or(name)
                            .to_owned();
                        self.delegations.insert(id.clone(), title);
                    }
                    "AskUserQuestion" => {
                        self.questions.insert(id.clone(), ());
                        return Some(self.state(ProgressTrigger::Question, now));
                    }
                    _ => {}
                }
                None
            }
            Event::ToolResult {
                id,
                content,
                is_error,
                ..
            } => {
                self.questions.remove(id);
                self.permissions
                    .retain(|_, call| call.as_deref() != Some(id));
                if self.delegations.remove(id).is_some() && self.delegations.is_empty() {
                    self.activity.clear();
                }
                if let Some(command) = self.commands.remove(id)
                    && !is_error
                    && let Some(proof) = proof_of(&command, &content.text())
                {
                    self.proof = Some(proof);
                }
                None
            }
            Event::SubagentActivity { id, title, .. } => {
                self.activity.insert(id.clone(), title.clone());
                None
            }
            Event::PermissionRequest { id, call, .. } => {
                self.permissions.insert(id.clone(), call.clone());
                Some(ProgressTrigger::Permission)
            }
            Event::PermissionWithdrawn { id, .. } => {
                self.permissions.remove(id);
                None
            }
            Event::TurnEnd { .. } => {
                self.settle();
                Some(ProgressTrigger::Turn)
            }
            Event::Interrupted { .. } => {
                self.settle();
                None
            }
            Event::Error { .. } => {
                self.settle();
                Some(ProgressTrigger::Failure)
            }
            _ => None,
        }?;
        Some(self.state(trigger, now))
    }

    /// The state the interval pushes at `now`, when it is due.
    pub(crate) fn tick(&mut self, now: Instant) -> Option<Progress> {
        let due = self.due()?;
        (now >= due && self.waiting() == 0).then(|| self.state(ProgressTrigger::Interval, now))
    }

    fn settle(&mut self) {
        self.working = false;
        self.questions.clear();
        self.permissions.clear();
        self.delegations.clear();
        self.activity.clear();
        self.commands.clear();
    }

    fn waiting(&self) -> u32 {
        (self.questions.len() + self.permissions.len()) as u32
    }

    /// Takes the new steps; a step newly done is a trigger.
    fn planned(&mut self, steps: &[PlanStep]) -> Option<ProgressTrigger> {
        let was_done = |text: &str| {
            self.steps
                .iter()
                .any(|step| step.text() == text && step.state() == StepState::Done)
        };
        let newly: Vec<DoneItem> = steps
            .iter()
            .filter(|step| step.state() == StepState::Done && !was_done(step.text()))
            .map(|step| DoneItem {
                text: step.text().to_owned(),
                proof: step
                    .proofs()
                    .last()
                    .map(crate::Proof::label)
                    .or_else(|| self.proof.clone()),
            })
            .collect();
        self.steps = steps.to_vec();
        if newly.is_empty() {
            return None;
        }
        self.proof = None;
        self.fresh.extend(newly);
        Some(ProgressTrigger::Step)
    }

    fn state(&mut self, trigger: ProgressTrigger, now: Instant) -> Progress {
        self.last = now;
        let doing = if self.delegations.is_empty() {
            self.steps
                .iter()
                .filter(|step| step.state() == StepState::Running)
                .map(|step| step.text().to_owned())
                .collect()
        } else if self.activity.is_empty() {
            self.delegations.values().cloned().collect()
        } else {
            self.activity.values().cloned().collect()
        };
        let finished = self
            .steps
            .iter()
            .filter(|step| step.state() == StepState::Done)
            .count() as u32;
        let total = self.steps.len() as u32;
        let next = self
            .steps
            .iter()
            .find(|step| step.state() == StepState::Pending)
            .map(|step| step.text().to_owned());
        let timed: Vec<u64> = self.steps.iter().filter_map(PlanStep::took).collect();
        Progress {
            trigger,
            done: std::mem::take(&mut self.fresh),
            doing,
            agents: self.delegations.len() as u32,
            next,
            finished,
            total,
            eta_secs: eta(&timed, total.saturating_sub(finished)),
            waiting: self.waiting(),
            question: !self.questions.is_empty(),
        }
    }
}

/// The mean time of the elements done times the elements left; `None` without a timed element.
pub(crate) fn eta(took: &[u64], left: u32) -> Option<u64> {
    if took.is_empty() {
        return None;
    }
    let mean = took.iter().sum::<u64>() / took.len() as u64;
    Some(mean * u64::from(left))
}

/// What a command that passed proves: a commit by its hash, or a check, a build or tests.
fn proof_of(command: &str, output: &str) -> Option<String> {
    if command.contains("git commit") {
        // `[main 1a2b3c4] message`
        let hash = output
            .lines()
            .find_map(|line| line.strip_prefix('[')?.split(']').next()?.split(' ').nth(1));
        return Some(match hash {
            Some(hash) => format!("commit {hash}"),
            None => "commit".into(),
        });
    }
    let checks = [
        "cargo check",
        "cargo test",
        "cargo build",
        "cargo clippy",
        "pnpm",
        "npm test",
        "pytest",
        "make",
    ];
    checks
        .iter()
        .any(|check| command.contains(check))
        .then(|| format!("`{}` ok", command.lines().next().unwrap_or(command).trim()))
}

/// Puts a [`ProgressWatch`] between a session and its host: each event goes on, followed by the
/// state it triggers; the interval pushes one while work runs. It ends when either side does.
pub(crate) async fn relay(
    session: SessionId,
    mut events: mpsc::Receiver<Event>,
    out: mpsc::Sender<Event>,
    interval: Duration,
    listeners: Vec<Arc<dyn ProgressListener>>,
) {
    let mut watch = ProgressWatch::new(interval, Instant::now());
    loop {
        let progress = match watch.due() {
            Some(due) => tokio::select! {
                event = events.recv() => match event {
                    Some(event) => {
                        let progress = watch.observe(&event, Instant::now());
                        if out.send(event).await.is_err() {
                            return;
                        }
                        progress
                    }
                    None => return,
                },
                () = tokio::time::sleep_until(due) => watch.tick(Instant::now()),
            },
            None => match events.recv().await {
                Some(event) => {
                    let progress = watch.observe(&event, Instant::now());
                    if out.send(event).await.is_err() {
                        return;
                    }
                    progress
                }
                None => return,
            },
        };
        if let Some(progress) = progress {
            for listener in &listeners {
                listener.pushed(&session, &progress);
            }
            let event = Event::Progress {
                session_id: session.clone(),
                progress,
            };
            if out.send(event).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tmrw_provider::{StopReason, ToolContent, Usage};

    fn sid() -> SessionId {
        SessionId("s".into())
    }

    fn plan(states: &[(&str, &str, Option<u64>)]) -> Event {
        let steps = states
            .iter()
            .map(|(text, state, took)| {
                let mut step = json!({"text": text, "state": state});
                if let Some(took) = took {
                    step["took"] = json!(took);
                }
                serde_json::from_value(step).expect("step")
            })
            .collect();
        Event::Plan {
            session_id: sid(),
            steps,
        }
    }

    fn started() -> Event {
        Event::TurnStarted {
            session_id: sid(),
            at: 0,
        }
    }

    #[test]
    fn a_step_done_pushes_with_its_proof_and_eta() {
        let now = Instant::now();
        let mut watch = ProgressWatch::new(PROGRESS_INTERVAL, now);
        watch.observe(&started(), now);
        assert!(
            watch
                .observe(
                    &plan(&[("a", "running", None), ("b", "pending", None)]),
                    now
                )
                .is_none()
        );
        watch.observe(
            &Event::ToolCall {
                session_id: sid(),
                id: "c".into(),
                name: "Bash".into(),
                input: json!({"command": "git commit -m x"}),
            },
            now,
        );
        watch.observe(
            &Event::ToolResult {
                session_id: sid(),
                id: "c".into(),
                content: ToolContent::Text("[main 1a2b3c4] x\n 1 file changed".into()),
                is_error: false,
                refusal: None,
                masked: 0,
            },
            now,
        );
        let state = watch
            .observe(
                &plan(&[
                    ("a", "done", Some(600)),
                    ("b", "running", None),
                    ("c", "pending", None),
                ]),
                now,
            )
            .expect("a step done pushes");
        assert_eq!(state.trigger(), ProgressTrigger::Step);
        assert_eq!(state.done()[0].proof(), Some("commit 1a2b3c4"));
        assert_eq!(state.doing(), ["b"]);
        assert_eq!(state.next(), Some("c"));
        assert_eq!((state.finished(), state.total()), (1, 3));
        assert_eq!(state.eta_secs(), Some(1200));
        assert_eq!(state.gauge(true), "1/3 · ETA 20 min");
        assert_eq!(state.waits(true), "rien n'attend");
    }

    #[test]
    fn a_step_done_carries_the_proof_of_the_plan_or_is_not_verified() {
        let now = Instant::now();
        let mut watch = ProgressWatch::new(PROGRESS_INTERVAL, now);
        watch.observe(&started(), now);
        watch.observe(
            &plan(&[("a", "running", None), ("b", "pending", None)]),
            now,
        );
        let step = |text: &str, proofs| {
            serde_json::from_value(json!({"text": text, "state": "done", "proofs": proofs}))
                .expect("step")
        };
        let state = watch
            .observe(
                &Event::Plan {
                    session_id: sid(),
                    steps: vec![
                        step("a", json!([{"kind": "commit", "sha": "abcdef1234"}])),
                        step("b", json!([])),
                    ],
                },
                now,
            )
            .expect("steps done push");
        assert_eq!(state.done()[0].proof(), Some("commit abcdef1"));
        assert!(state.done()[1].unverified());
        assert!(state.summary(false).contains("b (not verified)"));
    }

    #[test]
    fn blocking_and_turn_end_push() {
        let now = Instant::now();
        let mut watch = ProgressWatch::new(PROGRESS_INTERVAL, now);
        watch.observe(&started(), now);
        let asked = watch
            .observe(
                &Event::ToolCall {
                    session_id: sid(),
                    id: "q".into(),
                    name: "AskUserQuestion".into(),
                    input: json!({}),
                },
                now,
            )
            .expect("a question pushes");
        assert_eq!(asked.trigger(), ProgressTrigger::Question);
        assert_eq!(asked.waits(true), "1 question attend");
        let error = Event::Error {
            session_id: sid(),
            kind: tmrw_provider::ErrorKind::Network,
            message: "m".into(),
        };
        assert_eq!(
            watch.observe(&error, now).map(|p| p.trigger()),
            Some(ProgressTrigger::Failure)
        );
        let end = Event::TurnEnd {
            session_id: sid(),
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
        };
        assert_eq!(
            watch.observe(&end, now).map(|p| p.trigger()),
            Some(ProgressTrigger::Turn)
        );
    }

    #[test]
    fn the_interval_pushes_only_while_working() {
        let start = Instant::now();
        let mut watch = ProgressWatch::new(PROGRESS_INTERVAL, start);
        assert!(watch.tick(start + PROGRESS_INTERVAL).is_none(), "idle");
        watch.observe(&started(), start);
        assert!(watch.tick(start + Duration::from_secs(29 * 60)).is_none());
        let state = watch
            .tick(start + PROGRESS_INTERVAL)
            .expect("30 min of work push");
        assert_eq!(state.trigger(), ProgressTrigger::Interval);
        assert!(
            watch
                .tick(start + PROGRESS_INTERVAL + Duration::from_secs(60))
                .is_none(),
            "the next is 30 min later"
        );
        assert!(watch.tick(start + PROGRESS_INTERVAL * 2).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn the_relay_pushes_on_the_tokio_clock() {
        let (tx, rx) = mpsc::channel(8);
        let (out, mut host) = mpsc::channel(8);
        tokio::spawn(relay(sid(), rx, out, Duration::from_secs(60), Vec::new()));
        tx.send(started()).await.expect("sent");
        assert!(matches!(host.recv().await, Some(Event::TurnStarted { .. })));
        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(matches!(
            host.recv().await,
            Some(Event::Progress { progress, .. }) if progress.trigger() == ProgressTrigger::Interval
        ));
    }

    #[test]
    fn eta_needs_a_timed_element() {
        assert_eq!(eta(&[], 3), None);
        assert_eq!(eta(&[60, 120], 2), Some(180));
    }
}
