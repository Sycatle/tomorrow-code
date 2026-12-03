//! The memory of the terminal screen on a long session: the conversation of [`TURNS`] turns
//! replayed into a screen that has a host, which keeps the visible window and a margin and drops
//! the entries of the folded turns behind, to re-read them from the journal.
//!
//! Measured in a process of its own (the hidden `tui-point` command), like the web server, so that
//! no earlier heap blurs `RssAnon`. The messages are built and replayed [`CHUNK`] turns at a time,
//! so that the replayed history is not what the figure holds.

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tmrw_provider::{ContentBlock, Message, Role, ToolContent};
use tmrw_tui::{App, Header, Opened, SessionEntry, SessionHost, Switch};

use crate::load::{median, rss_anon_kib};

/// Turns of the scenario: the history length the targets speak of.
pub const TURNS: usize = 10_000;
/// Turns replayed at a time.
const CHUNK: usize = 100;

/// The screen's memory after [`TURNS`] turns, in KiB of `RssAnon`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TuiFootprint {
    /// Growth from an empty screen to one that holds the whole history.
    pub growth_kib: f64,
}

/// A host that opens nothing: it only lets the screen drop what the journal could give back.
#[derive(Debug)]
struct Quiet;

impl SessionHost for Quiet {
    fn models(&self) -> Vec<String> {
        Vec::new()
    }

    fn sessions(&self) -> Result<Vec<SessionEntry>, String> {
        Ok(Vec::new())
    }

    fn open(&self, _switch: Switch) -> BoxFuture<'static, Result<Opened, String>> {
        Box::pin(async { Err("the perf host opens nothing".to_owned()) })
    }
}

fn turn(n: usize) -> [Message; 4] {
    let call = format!("call-{n}");
    [
        Message {
            role: Role::User,
            content: vec![ContentBlock::text(format!(
                "Prompt {n}: read the file and tell me what the function does, in a few lines."
            ))],
        },
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::text("I read the file first."),
                ContentBlock::ToolUse {
                    id: call.clone(),
                    name: "Read".into(),
                    input: json!({ "file_path": format!("/work/src/file_{n}.rs") }),
                },
            ],
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: call,
                content: ToolContent::Text("fn main() {}\n".repeat(20)),
                is_error: false,
            }],
        },
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text(format!(
                "The function of file {n} does nothing but start, then return. {}",
                "It is a placeholder. ".repeat(10)
            ))],
        },
    ]
}

/// One measure, in this process.
pub fn run_point() -> TuiFootprint {
    let mut app = App::new(Header {
        model: "perf".into(),
        session_id: "perf".into(),
        permission_mode: "default".into(),
        cwd: "/work".into(),
        effort: None,
    })
    .with_host(std::sync::Arc::new(Quiet));
    let before = rss_anon_kib().unwrap_or(0) as f64;
    for first in (0..TURNS).step_by(CHUNK) {
        let messages = (first..first + CHUNK).flat_map(turn).collect::<Vec<_>>();
        app.replay(&messages);
    }
    let after = rss_anon_kib().unwrap_or(0) as f64;
    TuiFootprint {
        growth_kib: after - before,
    }
}

/// Runs [`run_point`] `runs` times, each in a fresh child process of this binary, and keeps the
/// median.
pub fn run_points(runs: usize) -> Result<TuiFootprint, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let samples = (0..runs.max(1))
        .map(|_| {
            let output = std::process::Command::new(&exe)
                .arg("tui-point")
                .stderr(std::process::Stdio::inherit())
                .output()
                .map_err(|error| format!("cannot start {}: {error}", exe.display()))?;
            if !output.status.success() {
                return Err(format!("tui point failed: {}", output.status));
            }
            serde_json::from_slice::<TuiFootprint>(&output.stdout)
                .map(|footprint| footprint.growth_kib)
                .map_err(|error| format!("tui point: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TuiFootprint {
        growth_kib: median(&samples),
    })
}
