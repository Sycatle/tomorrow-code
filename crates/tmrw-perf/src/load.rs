//! The load bench: N sessions of the current core, each resumed with a history of T turns, then
//! one live turn on every session at once.
//!
//! It drives `tmrw_core::Core` in-process on a multi-thread runtime of 2 to 4 workers, like `tmrw`
//! itself, with a scripted provider, the real tool registry and the journal writer: every message
//! of the live turns is committed. One *point* is one `(sessions, turns)`
//! pair measured in a process of its own, so that the heap of a previous point does not blur
//! `RssAnon`; `run_points` launches them and takes the median of several runs.
//!
//! Measured per point (all `values` of [`Point`]):
//! - `idle_rss_kib_per_session`: `RssAnon` growth after the resumes, over the session count;
//! - `idle_heap_kib_per_session`: the same from the allocator's live bytes (exact);
//! - `active_rss_kib_per_session`, `active_heap_kib_per_session`: after the live turn;
//! - `solo_first_response_ms`, `solo_turn_ms`: one prompt alone among the idle sessions, to its
//!   first event and to `TurnEnd`: what a user waits for (journal commits included). It runs on
//!   one of [`SOLO_TURNS`] extra sessions with the same history, opened after the idle memory
//!   and closed before the 50 turns, which are then the first turns of their sessions;
//! - `solo_turn_peak_heap_kib`: the highest live heap of a solo turn over the live heap at its
//!   prompt, the lowest of [`SOLO_TURNS`] solo turns on as many sessions. One of the two copies
//!   of the tool result (5.3 KiB) is freed by another thread before or after the session grows
//!   its next buffers, so one turn's peak moves by that much from run to run, and a buffer shared
//!   by the sessions grows now and then within a turn; the lowest is the transient that no
//!   interleaving avoids, the same on every run;
//! - `solo_turn_instr`, `turn_instr`: retired user-space instructions of the solo turn and of the
//!   50-session turn phase (prompts sent to the last `TurnEnd`, event draining of the bench
//!   included). The counter is opened before the runtime is built, with `inherit`, so its workers,
//!   its blocking pool and the journal thread are counted too; kernel time is not. These, not the
//!   milliseconds, are what the guard compares: see [`crate::instr`];
//! - `first_response_ms_{p50,p95,max}`: all sessions prompted at once, prompt sent to first event
//!   of the session;
//! - `turn_ms_{p50,p95,max}`: prompt sent to `TurnEnd`;
//! - `turn_allocs`, `turn_alloc_mib`: allocator counters over the 50 live turns, event draining of
//!   the bench included;
//! - `turn_peak_heap_mib`: the highest live heap of the 50 turns over the live heap before them.
//!   It adds up whichever turns overlap, so it moves with the interleaving: the guard compares it
//!   with its target only, 1.5 x the solo peak times the session count.
//!
//! Two costs of the bench itself made `solo_turn_instr` and `turn_instr` move between runs of the
//! same commit. The scripted provider reads only the last message of a request: a walk of the
//! history (`Transcript::iter` collects it into a `Vec` of 160 to 320 KB) costs as much as the
//! history, and the path of that allocation varied. And what the setup freed is sorted out
//! before the first measured turn (`alloc::release_freed`), not by whichever turn allocates
//! first.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::stream::{BoxStream, SelectAll};
use serde::{Deserialize, Serialize};
use tmrw_core::{AgentConfig, Command, Core, Event, JournaledMessage, ResumedHistory, SessionId};
use tmrw_provider::{
    Capabilities, ContentBlock, Message, Provider, ProviderError, Request, Role, SharedMessage,
    StopReason, StreamEvent, Usage,
};
use tmrw_store::{Journal, Writer};
use tmrw_tools::ToolRegistry;

use crate::instr::Instructions;
use crate::{alloc, workload};

/// Why a point is refused when a session compacted or masked: the window of the bench is
/// unbounded, so what it measured was not the conversation it was asked to.
const COMPACTED: &str = "a session masked or compacted its conversation during the measure";

/// One `(sessions, turns)` measurement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Point {
    /// Concurrent sessions.
    pub sessions: usize,
    /// Turns of history each session is resumed with.
    pub turns: usize,
    /// Size of one session's history as sent to the API, in KiB.
    pub history_kib: f64,
    /// See the module documentation.
    pub values: BTreeMap<String, f64>,
}

/// Replays what a model does for the turn: reads a file, then answers in a few deltas. It keeps
/// nothing of the requests it receives.
struct Scripted {
    file: String,
}

impl Provider for Scripted {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        // The request ends on the results of the tool it called: answer. Only the last message is
        // read, as `Transcript::iter` would cost the whole history to the bench, not to `tmrw`.
        let after_tool = request
            .messages
            .last()
            .is_some_and(SharedMessage::has_tool_results);
        let usage = Usage {
            input_tokens: 25,
            output_tokens: 120,
            ..Usage::default()
        };
        let events = if after_tool {
            let reply = "The file is read and the change is in place. ".repeat(6);
            let mut events: Vec<_> = reply
                .as_bytes()
                .chunks(40)
                .map(|chunk| {
                    Ok(StreamEvent::TextDelta {
                        text: String::from_utf8_lossy(chunk).into_owned(),
                    })
                })
                .collect();
            events.push(Ok(StreamEvent::MessageDone {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text { text: reply }],
                },
                usage,
                stop_reason: StopReason::EndTurn,
            }));
            events
        } else {
            let say = "I will read the file first.";
            vec![
                Ok(StreamEvent::TextDelta { text: say.into() }),
                Ok(StreamEvent::MessageDone {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![
                            ContentBlock::Text { text: say.into() },
                            ContentBlock::ToolUse {
                                id: "toolu_live".into(),
                                name: "Read".into(),
                                input: serde_json::json!({ "file_path": self.file }),
                            },
                        ],
                    },
                    usage,
                    stop_reason: StopReason::ToolUse,
                }),
            ]
        };
        futures::stream::iter(events).boxed()
    }

    /// An unbounded window, whatever the model: the point measures a long conversation as the
    /// session holds it, not its masking or its compaction.
    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            max_context: u64::MAX,
            ..Capabilities::default()
        }
    }
}

/// Measures one point in this process. Run it in a fresh process, with the counting allocator
/// installed.
///
/// # Errors
/// When the instruction counter is unavailable, or the core reports an error or goes silent for
/// 120 s.
/// `instructions` was opened before the runtime: `inherit` only covers threads created after it,
/// and the workers run the sessions.
pub async fn run_point(
    mut instructions: Instructions,
    sessions: usize,
    turns: usize,
) -> Result<Point, String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, workload::text(&mut workload::Rng::new(3), 5_000))
        .map_err(|error| error.to_string())?;
    let ids: Vec<_> = (0..sessions)
        .map(|index| SessionId(format!("session-{index:03}")))
        .collect();
    let solo_ids: Vec<_> = (0..SOLO_TURNS)
        .map(|index| SessionId(format!("solo-{index:03}")))
        .collect();
    let journal_path = dir.path().join("journal.db");
    let journal = Journal::open(&journal_path).map_err(|error| error.to_string())?;
    for id in ids.iter().chain(&solo_ids) {
        journal
            .open_session(&id.0, &dir.path().to_string_lossy())
            .map_err(|error| error.to_string())?;
    }
    drop(journal);
    let writer = Writer::start(&journal_path).map_err(|error| error.to_string())?;
    let root = dir.path().to_path_buf();
    let core = Core::new(AgentConfig {
        provider: Arc::new(Scripted {
            file: file.to_string_lossy().into_owned(),
        }),
        tools: Arc::new(move || ToolRegistry::core(&root)),
        model: "claude-sonnet-4-5".into(),
        system: workload::text(&mut workload::Rng::new(7), 8_000).into(),
        context: None,
        allowed_tools: None,
        effort: None,
        journal: Some(Arc::new(writer.clone())),
        max_turns: None,
    });
    settle().await;
    let start = Memory::now();

    // Each session has its own channels; the bench reads them all as one stream.
    let (commands, mut events, history_kib) = open_sessions(&core, &ids, turns)?;
    settle().await;
    let idle = Memory::now();

    // The solo turns run on sessions of their own, opened after the idle memory and closed
    // before the 50 turns: those measure first turns, and the memory per session counts the 50.
    let (solo_commands, mut solo_events, _) = open_sessions(&core, &solo_ids, turns)?;
    // What the setup freed is sorted out now, not by the first turn that allocates (see
    // `alloc::release_freed`).
    alloc::release_freed();

    // One prompt alone, the other sessions resident and idle: what a user waits for. The first
    // one gives the times and the instructions; the peak is the lowest of `SOLO_TURNS`, each on a
    // session of its own (see `solo_turn_peak_heap_kib` in the module documentation).
    let mut solo = None;
    let mut solo_peak = i64::MAX;
    for tx in &solo_commands {
        let turn = solo_turn(&mut instructions, tx, &mut solo_events).await?;
        solo_peak = solo_peak.min(turn.peak);
        solo.get_or_insert(turn);
    }
    let solo = solo.ok_or("no session to prompt")?;
    drop(solo_commands);
    // The solo sessions end once their commands close: their streams end with them.
    while tokio::time::timeout(Duration::from_secs(120), solo_events.next())
        .await
        .map_err(|_| "a solo session did not close for 120 s")?
        .is_some()
    {}
    settle().await;
    alloc::release_freed();

    alloc::reset_peak();
    let before = alloc::snapshot();
    instructions.start();
    let started = Instant::now();
    for tx in &commands {
        tx.send(Command::Prompt {
            text: PROMPT.into(),
            images: Vec::new(),
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    let mut first = vec![None; sessions];
    let mut done = vec![None; sessions];
    while done.iter().any(Option::is_none) {
        let event = next(&mut events).await?;
        let at = started.elapsed().as_secs_f64() * 1000.0;
        let session = match &event {
            Event::Error { message, .. } => return Err(format!("session error: {message}")),
            Event::Compacted { .. } => return Err(COMPACTED.into()),
            Event::TextDelta { session_id, .. }
            | Event::ToolCall { session_id, .. }
            | Event::TurnEnd { session_id, .. } => session_id,
            _ => continue,
        };
        let index = ids
            .iter()
            .position(|id| id == session)
            .ok_or("an event of an unknown session")?;
        first[index].get_or_insert(at);
        if matches!(event, Event::TurnEnd { .. }) {
            done[index] = Some(at);
        }
    }
    let turn_instr = instructions.stop();
    let after = alloc::snapshot();
    if let Some(error) = writer.take_error() {
        return Err(format!("journal error: {error}"));
    }
    settle().await;
    let active = Memory::now();

    // Masking is silent but journaled: a point that masked measured another conversation.
    let journal = Journal::open(&journal_path).map_err(|error| error.to_string())?;
    for id in ids.iter().chain(&solo_ids) {
        let edits = journal
            .context_edits(&id.0)
            .map_err(|error| error.to_string())?;
        if !edits.is_empty() {
            return Err(format!("{}: {COMPACTED}", id.0));
        }
    }
    drop(journal);

    let per_session = |end: &Memory, field: fn(&Memory) -> f64| {
        (field(end) - field(&start)) / sessions.max(1) as f64
    };
    let first: Vec<f64> = first.into_iter().flatten().collect();
    let done: Vec<f64> = done.into_iter().flatten().collect();
    let mut values = BTreeMap::new();
    values.insert(
        "idle_rss_kib_per_session".into(),
        per_session(&idle, |memory| memory.rss_kib),
    );
    values.insert(
        "idle_heap_kib_per_session".into(),
        per_session(&idle, |memory| memory.heap_kib),
    );
    values.insert(
        "active_rss_kib_per_session".into(),
        per_session(&active, |memory| memory.rss_kib),
    );
    values.insert(
        "active_heap_kib_per_session".into(),
        per_session(&active, |memory| memory.heap_kib),
    );
    values.insert(
        "solo_first_response_ms".into(),
        solo.first_ms.unwrap_or(0.0),
    );
    values.insert("solo_turn_ms".into(), solo.turn_ms);
    values.insert("solo_turn_instr".into(), solo.instr as f64);
    values.insert("turn_instr".into(), turn_instr as f64);
    for (name, series) in [("first_response_ms", &first), ("turn_ms", &done)] {
        values.insert(format!("{name}_p50"), percentile(series, 50));
        values.insert(format!("{name}_p95"), percentile(series, 95));
        values.insert(format!("{name}_max"), percentile(series, 100));
    }
    values.insert("turn_allocs".into(), (after.allocs - before.allocs) as f64);
    values.insert(
        "turn_alloc_mib".into(),
        (after.bytes - before.bytes) as f64 / 1_048_576.0,
    );
    values.insert("solo_turn_peak_heap_kib".into(), solo_peak as f64 / 1024.0);
    values.insert(
        "turn_peak_heap_mib".into(),
        (after.peak - before.live) as f64 / 1_048_576.0,
    );
    Ok(Point {
        sessions,
        turns,
        history_kib,
        values,
    })
}

const PROMPT: &str = "Read the notes and tell me what changed.";

type Events = SelectAll<BoxStream<'static, Event>>;

/// Opens `ids`, each resumed with its own copy of a `turns`-turn history, and returns their
/// command senders, their events as one stream, and the size of one history as sent, in KiB.
fn open_sessions(
    core: &Core,
    ids: &[SessionId],
    turns: usize,
) -> Result<(Vec<tokio::sync::mpsc::Sender<Command>>, Events, f64), String> {
    let template = workload::history(turns, 42);
    let journaled: Vec<_> = template.iter().map(SharedMessage::new).collect();
    let mut commands = Vec::with_capacity(ids.len());
    let mut events = SelectAll::new();
    for id in ids {
        // Each session reads its own rows from the journal: its bytes are not shared with the
        // other sessions'.
        let rows = journaled
            .iter()
            .map(|message| JournaledMessage {
                role: message.role(),
                json: message.content_json().to_owned(),
            })
            .collect();
        // A history made by the bench has never been edited.
        let history =
            ResumedHistory::replay(id, rows, Vec::new()).map_err(|error| error.to_string())?;
        let (tx, mut rx) = core.open(id.clone(), history);
        commands.push(tx);
        events.push(futures::stream::poll_fn(move |cx| rx.poll_recv(cx)).boxed());
    }
    Ok((
        commands,
        events,
        workload::wire_len(&template) as f64 / 1024.0,
    ))
}

/// Solo turns run one after the other, each on its own session, for the peak of the heap.
const SOLO_TURNS: usize = 5;

/// One prompt alone, measured from its sending to its `TurnEnd`.
struct Solo {
    first_ms: Option<f64>,
    turn_ms: f64,
    instr: u64,
    /// Highest live heap over the live heap at the prompt, in bytes.
    peak: i64,
}

async fn solo_turn(
    instructions: &mut Instructions,
    tx: &tokio::sync::mpsc::Sender<Command>,
    events: &mut Events,
) -> Result<Solo, String> {
    alloc::reset_peak();
    let live = alloc::snapshot().live;
    instructions.start();
    let started = Instant::now();
    tx.send(Command::Prompt {
        text: PROMPT.into(),
        images: Vec::new(),
    })
    .await
    .map_err(|error| error.to_string())?;
    let mut first_ms = None;
    loop {
        let event = next(events).await?;
        let at = started.elapsed().as_secs_f64() * 1000.0;
        match event {
            Event::Error { message, .. } => return Err(format!("session error: {message}")),
            Event::Compacted { .. } => return Err(COMPACTED.into()),
            Event::TextDelta { .. } | Event::ToolCall { .. } => {
                first_ms.get_or_insert(at);
            }
            Event::TurnEnd { .. } => break,
            _ => {}
        }
    }
    let turn_ms = started.elapsed().as_secs_f64() * 1000.0;
    let instr = instructions.stop();
    Ok(Solo {
        first_ms,
        turn_ms,
        instr,
        peak: alloc::snapshot().peak - live,
    })
}

async fn next(events: &mut Events) -> Result<Event, String> {
    tokio::time::timeout(Duration::from_secs(120), events.next())
        .await
        .map_err(|_| "no event for 120 s".to_string())?
        .ok_or_else(|| "the event channel closed".into())
}

/// Lets the core's tasks run until they have nothing left to do, so the memory read afterwards
/// is the resting one.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// Memory of this process at one instant.
struct Memory {
    /// `RssAnon`: anonymous resident memory, what a session costs that no other shares.
    rss_kib: f64,
    /// Live bytes of the counting allocator.
    heap_kib: f64,
}

impl Memory {
    fn now() -> Self {
        Self {
            rss_kib: rss_anon_kib().unwrap_or(0) as f64,
            heap_kib: alloc::snapshot().live as f64 / 1024.0,
        }
    }
}

/// `RssAnon` of this process, in KiB. Linux only.
pub fn rss_anon_kib() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("RssAnon:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// The `p`th percentile (nearest rank) of a series; 0 when it is empty.
pub fn percentile(series: &[f64], p: usize) -> f64 {
    let mut sorted = series.to_vec();
    sorted.sort_by(f64::total_cmp);
    match sorted.len() {
        0 => 0.0,
        len => sorted[(len * p).div_ceil(100).clamp(1, len) - 1],
    }
}

/// The median of a series; 0 when it is empty.
pub fn median(series: &[f64]) -> f64 {
    percentile(series, 50)
}

/// Runs every `(turns)` point `runs` times, each in a fresh child process of this binary, and
/// keeps the median of every value. `progress` receives a line per child.
///
/// # Errors
/// When a child fails or prints something that is not a [`Point`].
pub fn run_points(
    sessions: usize,
    turns: &[usize],
    runs: usize,
    progress: &mut dyn FnMut(String),
) -> Result<Vec<Point>, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    turns
        .iter()
        .map(|&turns| {
            let samples = (0..runs.max(1))
                .map(|run| {
                    progress(format!(
                        "load: {sessions} sessions x {turns} turns, run {}",
                        run + 1
                    ));
                    let output = std::process::Command::new(&exe)
                        .args([
                            "point",
                            "--sessions",
                            &sessions.to_string(),
                            "--turns",
                            &turns.to_string(),
                        ])
                        .stderr(std::process::Stdio::inherit())
                        .output()
                        .map_err(|error| format!("cannot start {}: {error}", exe.display()))?;
                    if !output.status.success() {
                        return Err(format!(
                            "point {sessions}x{turns} failed: {}",
                            output.status
                        ));
                    }
                    serde_json::from_slice::<Point>(&output.stdout)
                        .map_err(|error| format!("point {sessions}x{turns}: {error}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let values = samples[0]
                .values
                .keys()
                .map(|key| {
                    let series: Vec<f64> = samples.iter().map(|point| point.values[key]).collect();
                    (key.clone(), median(&series))
                })
                .collect();
            Ok(Point {
                values,
                ..samples[0].clone()
            })
        })
        .collect()
}
