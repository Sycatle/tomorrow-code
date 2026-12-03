//! The lifecycle of each hook run, for a host that shows it: `--include-hook-events` prints it
//! as `system/hook_started` and `system/hook_response` lines.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::event::HookEvent;
use crate::handler::Response;

/// One step of a hook run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookLine {
    Started {
        id: String,
        /// `PreToolUse:Bash`, `SessionStart:startup`.
        name: String,
        event: HookEvent,
        /// `statusMessage` of the hook.
        status: Option<String>,
    },
    /// What the hook has printed so far, heard once before its end.
    Progress {
        id: String,
        name: String,
        event: HookEvent,
        stdout: String,
        stderr: String,
    },
    Response {
        id: String,
        name: String,
        event: HookEvent,
        stdout: String,
        stderr: String,
        exit_code: Option<i32>,
        outcome: RunOutcome,
    },
}

/// How a hook run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// It exited 0.
    Success,
    /// It exited with another code, or did not start.
    Error,
    /// It ran past its timeout.
    Cancelled,
}

impl RunOutcome {
    /// Its name in Claude Code's `hook_response` line.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
            Self::Cancelled => "cancelled",
        }
    }
}

/// What the host gives the engine to hear of each hook run.
pub trait HookObserver: Send + Sync {
    fn observe(&self, line: HookLine);
}

/// The id of a run: unique in the process.
pub(crate) fn run_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "hook-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A run that reports its output while it goes on.
pub(crate) struct Live {
    observer: std::sync::Arc<dyn HookObserver>,
    id: String,
    name: String,
    event: HookEvent,
    told: std::sync::atomic::AtomicBool,
}

impl Live {
    pub(crate) fn new(
        observer: std::sync::Arc<dyn HookObserver>,
        id: String,
        name: String,
        event: HookEvent,
    ) -> Self {
        Self {
            observer,
            id,
            name,
            event,
            told: false.into(),
        }
    }

    pub(crate) fn report(&self, stdout: &str, stderr: &str) {
        self.told.store(true, Ordering::Relaxed);
        self.observer.observe(HookLine::Progress {
            id: self.id.clone(),
            name: self.name.clone(),
            event: self.event,
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        });
    }

    pub(crate) fn was_told(&self) -> bool {
        self.told.load(Ordering::Relaxed)
    }
}

/// Tells `observer` how run `id` ended: its output so far unless `told` already, then its end.
pub(crate) fn finish(
    observer: &dyn HookObserver,
    id: String,
    name: String,
    event: HookEvent,
    response: &Response,
    told: bool,
) {
    let ended = self::response(id.clone(), name.clone(), event, response);
    if let HookLine::Response { stdout, stderr, .. } = &ended
        && !told
        && !(stdout.is_empty() && stderr.is_empty())
    {
        observer.observe(HookLine::Progress {
            id,
            name,
            event,
            stdout: stdout.clone(),
            stderr: stderr.clone(),
        });
    }
    observer.observe(ended);
}

/// The line that ends run `id` with `response`.
fn response(id: String, name: String, event: HookEvent, response: &Response) -> HookLine {
    let (stdout, stderr, exit_code, outcome) = match response {
        Response::Exited {
            code,
            stdout,
            stderr,
        } => (
            stdout.clone(),
            stderr.clone(),
            *code,
            match code {
                Some(0) => RunOutcome::Success,
                _ => RunOutcome::Error,
            },
        ),
        Response::Failed(error) => (String::new(), error.clone(), None, RunOutcome::Error),
        Response::TimedOut => (String::new(), String::new(), None, RunOutcome::Cancelled),
    };
    HookLine::Response {
        id,
        name,
        event,
        stdout,
        stderr,
        exit_code,
        outcome,
    }
}

/// The `statusMessage` of the hooks that run now, for the line that waits.
#[derive(Debug, Default)]
pub struct HookStatus {
    running: std::sync::Mutex<Vec<(String, String)>>,
}

impl HookStatus {
    /// The message of the hook that started last and still runs.
    pub fn current(&self) -> Option<String> {
        let running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        running.last().map(|(_, text)| text.clone())
    }
}

impl HookObserver for HookStatus {
    fn observe(&self, line: HookLine) {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        match line {
            HookLine::Started {
                id,
                status: Some(text),
                ..
            } => running.push((id, text)),
            HookLine::Progress { .. } => {}
            HookLine::Response { id, .. } => running.retain(|(run, _)| *run != id),
            HookLine::Started { .. } => {}
        }
    }
}
