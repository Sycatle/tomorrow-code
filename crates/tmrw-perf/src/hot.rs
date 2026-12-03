//! Micro-benches of the hot paths: request preparation (`prepare` of the Anthropic adapter),
//! journal append, SSE stream decoding, `Glob` over a tree of 100 000 files and the masking of
//! secrets in a tool result.
//!
//! The workloads live here once; `cargo bench -p tmrw-perf` (divan) and the guard
//! (`bench/perf.sh`) both run them. The guard times them itself rather than reading divan's
//! output, which has no machine-readable form: noise is additive, so a case is timed in many
//! batches and the fastest batch stands for it. The same batches count retired user-space
//! instructions, the figure the guard gates CPU cost on (see [`crate::instr`]).

use std::hint::black_box;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tmrw_policy::SecretScanner;
use tmrw_provider::bench::{self, Adapter, Preparer};
use tmrw_provider::{ContentBlock, Message, Request, Role, SharedMessage, Transcript};
use tmrw_store::Journal;
use tmrw_tools::{Glob, Tool};

use crate::alloc;
use crate::instr::Instructions;
use crate::workload;

/// One timed case.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Micro {
    /// `group/case`, stable: the baseline is keyed on it.
    pub name: String,
    /// Nanoseconds per call in the fastest batch. Wall-clock: informative, frequency-dependent.
    pub ns: f64,
    /// Retired user-space instructions per call in the batch that retired the fewest.
    pub instr: u64,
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

/// The history lengths the request after another is timed at.
pub const NEXT_TURNS: [usize; 3] = [100, 1_000, 10_000];

/// The length of the history the peak allocation is measured at.
pub const PEAK_TURNS: usize = 1_000;

/// The request after another: a conversation the adapter has already prepared a request for, and
/// the message the session adds before the next one. The cost of a call must not depend on the
/// length of the conversation.
pub struct NextRequest {
    preparer: Preparer,
    request: Request,
    base: Transcript,
    added: SharedMessage,
}

impl NextRequest {
    /// Prepares the request of a conversation of `turns` turns, so that the next one is warm.
    pub fn new(adapter: Adapter, turns: usize) -> Self {
        Self::of(adapter, workload::request(turns))
    }

    /// The same for the Anthropic adapter on a session that opens with frozen context.
    pub fn frozen(turns: usize) -> Self {
        Self::of(Adapter::Anthropic, workload::frozen_request(turns))
    }

    fn of(adapter: Adapter, mut request: Request) -> Self {
        let preparer = Preparer::new(adapter);
        preparer.prepare(&request);
        let base = std::mem::take(&mut request.messages);
        Self {
            preparer,
            request,
            base,
            added: SharedMessage::new(&Message {
                role: Role::User,
                content: vec![ContentBlock::text("And the tests?")],
            }),
        }
    }

    /// Adds a message to the conversation of the last request and prepares the request that
    /// carries it, returning its size in bytes.
    pub fn prepare(&mut self) -> usize {
        let mut messages = self.base.clone();
        messages.push(self.added.clone());
        self.request.messages = messages;
        self.preparer.prepare(&self.request).bytes
    }
}

/// The allocation of one request on a conversation no request was made for yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Peak {
    /// The adapter.
    pub name: String,
    /// The messages of the history as the journal holds them, in bytes.
    pub history_bytes: u64,
    /// The most the live bytes rose above their size before the request.
    pub peak_bytes: u64,
}

impl Peak {
    /// What the request holds, as a multiple of the history.
    pub fn ratio(&self) -> f64 {
        self.peak_bytes as f64 / self.history_bytes.max(1) as f64
    }
}

/// Measures the peak allocation of each adapter preparing its first request.
pub fn peaks() -> Vec<Peak> {
    Adapter::ALL
        .into_iter()
        .map(|adapter| {
            let request = workload::request(PEAK_TURNS);
            let history_bytes: usize = request
                .messages
                .iter()
                .map(|message| message.content_json().len())
                .sum();
            let preparer = Preparer::new(adapter);
            let before = alloc::snapshot().live;
            alloc::reset_peak();
            black_box(preparer.prepare(black_box(&request)));
            let peak = alloc::snapshot().peak - before;
            Peak {
                name: adapter.name().into(),
                history_bytes: history_bytes as u64,
                peak_bytes: peak.max(0) as u64,
            }
        })
        .collect()
}

/// An open journal in a throwaway directory (the filesystem of `$TMPDIR`, with its real fsync)
/// and the message to append to it.
pub struct JournalCase {
    _dir: tempfile::TempDir,
    journal: Journal,
    message: SharedMessage,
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
            message: SharedMessage::new(&Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "toolu_bench".into(),
                    content: workload::text(&mut rng, 3_000).into(),
                    is_error: false,
                }],
            }),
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
///
/// # Errors
/// When the instruction counter is unavailable.
pub fn run_all() -> Result<Vec<Micro>, String> {
    let mut instructions = Instructions::open()?;
    let mut out = Vec::new();
    let anthropic = Preparer::new(Adapter::Anthropic);
    for (turns, request) in requests() {
        out.push(time(
            &format!("prepare/{turns}_turns"),
            &mut instructions,
            || {
                black_box(anthropic.prepare(black_box(&request)));
            },
        ));
    }
    for adapter in Adapter::ALL {
        for turns in NEXT_TURNS {
            let mut next = NextRequest::new(adapter, turns);
            out.push(time(
                &format!("next_request/{}/{turns}_turns", adapter.name()),
                &mut instructions,
                || {
                    black_box(next.prepare());
                },
            ));
        }
    }
    for turns in NEXT_TURNS {
        let mut next = NextRequest::frozen(turns);
        out.push(time(
            &format!("next_request/anthropic_frozen/{turns}_turns"),
            &mut instructions,
            || {
                black_box(next.prepare());
            },
        ));
    }
    let journal = JournalCase::new();
    out.push(time("journal/append_3kb", &mut instructions, || {
        journal.append();
    }));
    let sse = workload::sse_stream();
    out.push(time("sse/decode_stream", &mut instructions, || {
        black_box(bench::decode_stream(black_box(&sse), 1_400));
    }));
    let glob = GlobCase::new();
    out.push(time("glob/100k_files", &mut instructions, || {
        black_box(glob.find());
    }));
    let mut mask = MaskCase::new();
    out.push(time("secrets/mask_28kb_none", &mut instructions, || {
        black_box(mask.clean());
    }));
    out.push(time("secrets/mask_28kb_three", &mut instructions, || {
        black_box(mask.three());
    }));
    // Last: the pool refills in the background, which would count under the benches after it.
    let pool = PoolCase::new()?;
    out.push(time(
        "worktree/pool_take_give_back",
        &mut instructions,
        || {
            pool.cycle();
        },
    ));
    Ok(out)
}

/// The warm pool of worktrees over a small repository: a place taken and given back, the cost a
/// subagent pays for its worktree once the pool exists.
pub struct PoolCase {
    runtime: tokio::runtime::Runtime,
    service: tmrw_worktree::Worktrees,
    root: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl PoolCase {
    pub fn new() -> Result<Self, String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = dir.path().to_path_buf();
        std::fs::write(root.join("a.txt"), "a").map_err(|error| error.to_string())?;
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=perf",
                "-c",
                "user.email=perf@localhost",
                "commit",
                "-qm",
                "base",
            ],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .status()
                .map_err(|error| error.to_string())?;
            if !status.success() {
                return Err(format!("git {args:?} failed"));
            }
        }
        let settings = tmrw_worktree::WorktreeSettings {
            base_ref: tmrw_worktree::BaseRef::Head,
            pool: Some(2),
            ..tmrw_worktree::WorktreeSettings::default()
        };
        let case = Self {
            runtime: tokio::runtime::Runtime::new().map_err(|error| error.to_string())?,
            service: tmrw_worktree::Worktrees::new(tmrw_hooks::Hooks::default(), settings),
            root,
            _dir: dir,
        };
        case.cycle();
        Ok(case)
    }

    pub fn cycle(&self) {
        self.runtime.block_on(async {
            let made = self
                .service
                .create(tmrw_worktree::Request {
                    owner: "perf",
                    session: "perf",
                    launch: &self.root,
                    name: "perf",
                    branch: "perf",
                    what: "worktree",
                    pooled: true,
                })
                .await
                .expect("a pooled worktree");
            self.service
                .remove("perf", &made.root, &made.path, made.branch.as_deref())
                .await
                .expect("the place given back");
        });
    }
}

/// A tool result of 28 KB, near the most a tool returns: text, URLs and words that start like a
/// token, with no secret or with three. Each result of each tool goes through the scanner.
pub struct MaskCase {
    clean: String,
    three: String,
}

impl MaskCase {
    /// Builds both results. The secrets are fakes made at run time.
    pub fn new() -> Self {
        let mut rng = workload::Rng::new(11);
        let mut clean = String::with_capacity(28_400);
        while clean.len() < 28_000 {
            clean.push_str(&workload::text(&mut rng, 900));
            clean.push_str(
                "\nsee https://docs.rs/regex/latest/regex/ and http://localhost:8080/health, \
                 task-runner sk-learn eyJhbGciOi AKIA bearer of news\n",
            );
        }
        let token = |prefix: &str, len: usize| -> String {
            let body: String = (0..len)
                .map(|i| char::from(b'a' + (i * 7 % 26) as u8))
                .collect();
            [prefix, &body].concat()
        };
        let three = [
            &clean[..9_000],
            " ",
            &token("ghp_", 36),
            "\n",
            &clean[9_000..18_000],
            " postgres://app:hunter2@db:5432/app ",
            &clean[18_000..27_000],
            " ",
            &token("sk-ant-api03-", 93),
        ]
        .concat();
        Self { clean, three }
    }

    /// Masks the result without a secret: it is left as it is, nothing allocated.
    pub fn clean(&mut self) -> usize {
        SecretScanner::shared().mask(&mut self.clean)
    }

    /// Masks a copy of the result with three secrets (the copy counts).
    pub fn three(&self) -> usize {
        let mut text = self.three.clone();
        SecretScanner::shared().mask(&mut text)
    }
}

impl Default for MaskCase {
    fn default() -> Self {
        Self::new()
    }
}

/// A tree of [`GlobCase::FILES`] files in a throwaway directory, and the `Glob` tool of a
/// session in it: a call after the first is what a session pays for each of its globs.
pub struct GlobCase {
    _dir: tempfile::TempDir,
    runtime: tokio::runtime::Runtime,
    glob: Glob,
}

impl GlobCase {
    /// The files of the tree: 100 folders of 10 folders of 100 files, one in a hundred a `.rs`.
    pub const FILES: usize = 100_000;

    /// Creates the tree.
    ///
    /// # Panics
    /// When the tree cannot be created.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        for top in 0..100 {
            for sub in 0..10 {
                let folder = dir.path().join(format!("m{top}/s{sub}"));
                std::fs::create_dir_all(&folder).expect("a folder");
                for file in 0..Self::FILES / 1_000 {
                    let extension = if file == 0 { "rs" } else { "txt" };
                    std::fs::write(folder.join(format!("f{file}.{extension}")), "")
                        .expect("a file");
                }
                settle(&folder);
            }
            settle(&dir.path().join(format!("m{top}")));
        }
        settle(dir.path());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .expect("a runtime");
        let glob = Glob::new(dir.path().to_path_buf());
        Self {
            _dir: dir,
            runtime,
            glob,
        }
    }

    /// Finds the 1 000 `.rs` files of the tree, of which the first 100 come back.
    ///
    /// # Panics
    /// When the call fails.
    pub fn find(&self) -> String {
        self.runtime
            .block_on(self.glob.call(serde_json::json!({ "pattern": "**/*.rs" })))
            .expect("a glob")
    }
}

/// Dates `folder` an hour back, as a tree at rest: a folder changed in the last seconds is read
/// again by each glob, its time being too close to tell a later change.
fn settle(folder: &std::path::Path) {
    let past = std::time::SystemTime::now() - Duration::from_secs(3_600);
    std::fs::File::open(folder)
        .and_then(|folder| folder.set_modified(past))
        .expect("a folder dated back");
}

impl Default for GlobCase {
    fn default() -> Self {
        Self::new()
    }
}

const BATCHES: usize = 21;
const BATCH_TARGET: Duration = Duration::from_millis(40);

/// Times `call`: one call under the allocation counters, then `BATCHES` batches sized to last
/// about 40 ms, keeping the fastest time and, separately, the fewest instructions per call.
pub fn time(name: &str, instructions: &mut Instructions, mut call: impl FnMut()) -> Micro {
    call();
    let before = alloc::snapshot();
    call();
    let after = alloc::snapshot();

    let started = Instant::now();
    call();
    let once = started.elapsed().max(Duration::from_nanos(1));
    let iterations = (BATCH_TARGET.as_nanos() / once.as_nanos()).clamp(1, 1_000_000) as u32;
    let (ns, instr) = (0..BATCHES)
        .map(|_| {
            // The counter starts before the clock and stops after it: its ioctls are not timed.
            instructions.start();
            let started = Instant::now();
            for _ in 0..iterations {
                call();
            }
            let elapsed = started.elapsed();
            let retired = instructions.stop();
            (
                elapsed.as_nanos() as f64 / f64::from(iterations),
                retired / u64::from(iterations),
            )
        })
        .fold((f64::INFINITY, u64::MAX), |best, batch| {
            (best.0.min(batch.0), best.1.min(batch.1))
        });
    Micro {
        name: name.into(),
        ns,
        instr,
        allocs: after.allocs - before.allocs,
        bytes: after.bytes - before.bytes,
    }
}
