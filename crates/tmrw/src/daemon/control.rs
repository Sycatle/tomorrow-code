//! The control channel of a session to the daemon: it publishes what the session does (works,
//! waits and for what, idle) with a beat, and brings back the list of the other sessions that
//! wait. It connects in the background: with no daemon it costs nothing, not even to the first
//! keystroke.

use std::path::PathBuf;

use serde_json::{Value, json};
use tmrw_core::{Event, SessionId, Topic, WaitingSession};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, watch};

use super::jobs::{BEAT_EVERY, JobState};
use super::protocol::{self, Request};

/// What the session says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Published {
    state: JobState,
    waiting_for: Option<String>,
}

/// The session's end of the channel.
pub struct Control {
    state: watch::Sender<Published>,
}

impl Control {
    /// Opens the channel to the daemon's `socket` in the background. The sessions that wait come
    /// back on the receiver, each time the list changes.
    pub fn start(
        socket: PathBuf,
        id: String,
        cwd: PathBuf,
    ) -> (Self, mpsc::UnboundedReceiver<Vec<WaitingSession>>) {
        let (state, changes) = watch::channel(Published {
            state: JobState::Idle,
            waiting_for: None,
        });
        let (waiting, listed) = mpsc::unbounded_channel();
        tokio::spawn(Self::run(socket, id, cwd, changes, waiting));
        (Self { state }, listed)
    }

    fn report(&self, state: JobState, waiting_for: Option<String>) {
        self.state.send_if_modified(|published| {
            let next = Published { state, waiting_for };
            let changed = *published != next;
            *published = next;
            changed
        });
    }

    async fn run(
        socket: PathBuf,
        id: String,
        cwd: PathBuf,
        mut changes: watch::Receiver<Published>,
        waiting: mpsc::UnboundedSender<Vec<WaitingSession>>,
    ) {
        let Ok(stream) = UnixStream::connect(&socket).await else {
            return;
        };
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut beat = tokio::time::interval(BEAT_EVERY);
        let mut next_id = 1u64;
        let mut send = |method: &str, params: Value| {
            next_id += 1;
            let mut line =
                serde_json::to_vec(&Request::new(next_id, method, params)).unwrap_or_default();
            line.push(b'\n');
            line
        };
        let state_line = |published: &Published| {
            json!({
                "id": id,
                "state": published.state,
                "waiting_for": published.waiting_for,
                "cwd": cwd,
                "pid": std::process::id(),
            })
        };
        let first = send(
            protocol::JOB_STATE,
            state_line(&changes.borrow_and_update()),
        );
        if write.write_all(&first).await.is_err() {
            return;
        }
        loop {
            let line = tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let params = state_line(&changes.borrow_and_update());
                    send(protocol::JOB_STATE, params)
                }
                _ = beat.tick() => send(protocol::JOB_BEAT, json!({ "id": id })),
                incoming = lines.next_line() => match incoming {
                    Ok(Some(text)) => {
                        if let Some(list) = Self::waiting_list(&text) {
                            let _ = waiting.send(list);
                        }
                        continue;
                    }
                    _ => return,
                },
            };
            if write.write_all(&line).await.is_err() {
                return;
            }
        }
    }

    fn waiting_list(text: &str) -> Option<Vec<WaitingSession>> {
        let message: Value = serde_json::from_str(text).ok()?;
        (message["method"] == "waiting")
            .then(|| serde_json::from_value(message["params"]["sessions"].clone()).ok())?
    }

    /// What `event` makes of the state, with what the session waits for.
    fn state_after(event: &Event) -> Option<(JobState, Option<String>)> {
        match event {
            Event::TurnStarted { .. } | Event::ToolResult { .. } => Some((JobState::Working, None)),
            Event::PermissionRequest { question, .. } => {
                let what = match &question.topic {
                    Topic::Inquiry(_) => "a question".to_owned(),
                    Topic::ExitPlan { .. } => "a plan to approve".to_owned(),
                    _ => format!("permission for {}", question.tool),
                };
                Some((JobState::Waiting, Some(what)))
            }
            Event::TurnEnd { .. } | Event::Interrupted { .. } | Event::Error { .. } => {
                Some((JobState::Idle, None))
            }
            _ => None,
        }
    }

    /// Passes the events of the session on, publishing its state as they say it, and adds the
    /// [`Event::Waiting`] that the daemon's list makes.
    pub fn relay(
        self,
        session: SessionId,
        mut waiting: mpsc::UnboundedReceiver<Vec<WaitingSession>>,
        mut events: mpsc::Receiver<Event>,
    ) -> mpsc::Receiver<Event> {
        let (sender, relayed) = mpsc::channel(events.max_capacity());
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    event = events.recv() => match event {
                        Some(event) => {
                            if let Some((state, waiting_for)) = Self::state_after(&event) {
                                self.report(state, waiting_for);
                            }
                            event
                        }
                        None => return,
                    },
                    Some(sessions) = waiting.recv() => Event::Waiting {
                        session_id: session.clone(),
                        sessions,
                    },
                };
                if sender.send(event).await.is_err() {
                    return;
                }
            }
        });
        relayed
    }
}
