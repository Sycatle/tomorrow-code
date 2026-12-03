//! The heartbeat of a `stream-json` run, as Claude Code 2.1.330 gives it: a `tool_progress` line
//! every 30 s for each call that runs without output, a `keep_alive` line when nothing at all was
//! printed for as long (a long model call, a hook), so that a client does not take the run for
//! dead.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long a run stays quiet before it says it is alive.
pub const PERIOD: Duration = Duration::from_secs(30);

/// A call that runs.
struct Running {
    name: String,
    started: Instant,
    /// When it last printed, or was said to run.
    heard: Instant,
}

/// What runs, and when the run last printed.
pub struct Pulse {
    session_id: String,
    running: HashMap<String, Running>,
    heard: Instant,
}

impl Pulse {
    pub fn new(session_id: &str) -> Self {
        Self {
            session_id: session_id.to_owned(),
            running: HashMap::new(),
            heard: Instant::now(),
        }
    }

    /// Something of the turn was heard: the run is not quiet.
    pub fn heard(&mut self) {
        self.heard = Instant::now();
    }

    /// The call `id` of the tool `name` started.
    pub fn started(&mut self, id: &str, name: &str) {
        let now = Instant::now();
        let running = Running {
            name: name.to_owned(),
            started: now,
            heard: now,
        };
        self.running.insert(id.to_owned(), running);
    }

    /// The call `id` printed something.
    pub fn progressed(&mut self, id: &str) {
        if let Some(running) = self.running.get_mut(id) {
            running.heard = Instant::now();
        }
    }

    /// The call `id` has its result.
    pub fn ended(&mut self, id: &str) {
        self.running.remove(id);
    }

    /// The lines to print now: a `tool_progress` for each call quiet for [`PERIOD`], else a
    /// `keep_alive` when the whole run was.
    pub fn beat(&mut self) -> Vec<Value> {
        let now = Instant::now();
        let mut lines = Vec::new();
        for (id, running) in &mut self.running {
            if now.duration_since(running.heard) < PERIOD {
                continue;
            }
            running.heard = now;
            lines.push(json!({
                "type": "tool_progress",
                "tool_use_id": id,
                "tool_name": running.name,
                "parent_tool_use_id": null,
                "elapsed_time_seconds": now.duration_since(running.started).as_secs(),
                "heartbeat": true,
                "session_id": self.session_id,
                "uuid": crate::session::uuid(),
            }));
        }
        if lines.is_empty() && now.duration_since(self.heard) >= PERIOD {
            lines.push(json!({ "type": "keep_alive" }));
        }
        if !lines.is_empty() {
            self.heard = now;
        }
        lines
    }
}
