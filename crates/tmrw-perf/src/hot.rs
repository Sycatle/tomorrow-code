//! Micro-benches of the hot paths: request preparation (`prepare` of the Anthropic adapter),
//! journal append and SSE stream decoding.
//!
//! The workloads live here once; `cargo bench -p tmrw-perf` (divan) and the guard
//! (`bench/perf.sh`) both run them. The guard times them itself rather than reading divan's
//! output, which has no machine-readable form: noise is additive, so a case is timed in many
//! batches and the fastest batch stands for it.

use std::hint::black_box;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tmrw_provider::{ContentBlock, Message, Request, Role, bench};
use tmrw_store::Journal;

use crate::alloc;
use crate::workload;

/// One timed case.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Micro {
    /// `group/case`, stable: the baseline is keyed on it.
    pub name: String,
    /// Nanoseconds per call in the fastest batch.
    pub ns: f64,
    /// Allocation calls of one call. Deterministic.
    pub allocs: u64,
    /// Bytes requested by one call. Deterministic.
    pub bytes: u64,
}

/// The requests `prepare` is timed on: a short and a long conversation.
pub fn requests() -> [(usize, Request); 2] {
    [
        (100, workload::request(100)),
        (1_000, workload::request(1_000)),
    ]
}

/// An open journal in a throwaway directory (the filesystem of `$TMPDIR`, with its real fsync)
/// and the message to append to it.
pub struct JournalCase {
    _dir: tempfile::TempDir,
    journal: Journal,
    message: Message,
}

impl JournalCase {
    /// Creates the journal and its session.
    ///
    /// # Panics
    /// When the journal cannot be created.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let journal = Journal::open(dir.path().join("journal.db")).expect("a journal");
        journal
            .open_session("bench", "/home/dev/project")
            .expect("a session");
        let mut rng = workload::Rng::new(5);
        Self {
            _dir: dir,
            journal,
            message: Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "toolu_bench".into(),
                    content: workload::text(&mut rng, 3_000).into(),
                    is_error: false,
                }],
            },
        }
    }

    /// Appends one tool-result message (3 KB), a transaction of its own.
    ///
    /// # Panics
    /// When the append fails.
    pub fn append(&self) {
        self.journal
            .append("bench", &self.message)
            .expect("an append");
    }
}

impl Default for JournalCase {
    fn default() -> Self {
        Self::new()
    }
}

/// Times every case.
pub fn run_all() -> Vec<Micro> {
    let mut out = Vec::new();
    for (turns, request) in requests() {
        out.push(time(&format!("prepare/{turns}_turns"), || {
            black_box(bench::prepare_body(black_box(&request), true));
        }));
    }
    let journal = JournalCase::new();
    out.push(time("journal/append_3kb", || journal.append()));
    let sse = workload::sse_stream();
    out.push(time("sse/decode_stream", || {
        black_box(bench::decode_stream(black_box(&sse), 1_400));
    }));
    out
}

const BATCHES: usize = 21;
const BATCH_TARGET: Duration = Duration::from_millis(40);

/// Times `call`: one call under the allocation counters, then `BATCHES` batches sized to last
/// about 40 ms, keeping the fastest.
pub fn time(name: &str, mut call: impl FnMut()) -> Micro {
    call();
    let before = alloc::snapshot();
    call();
    let after = alloc::snapshot();

    let started = Instant::now();
    call();
    let once = started.elapsed().max(Duration::from_nanos(1));
    let iterations = (BATCH_TARGET.as_nanos() / once.as_nanos()).clamp(1, 1_000_000) as u32;
    let ns = (0..BATCHES)
        .map(|_| {
            let started = Instant::now();
            for _ in 0..iterations {
                call();
            }
            started.elapsed().as_nanos() as f64 / f64::from(iterations)
        })
        .fold(f64::INFINITY, f64::min);
    Micro {
        name: name.into(),
        ns,
        allocs: after.allocs - before.allocs,
        bytes: after.bytes - before.bytes,
    }
}
