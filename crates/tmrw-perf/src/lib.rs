//! Performance bench of `tmrw`: a load bench over the current core, micro-benches of the hot
//! paths, and the local guard that compares both with the committed baseline.
//!
//! This crate is a development tool: nothing in `tmrw` depends on it, and its counting
//! allocator is installed in its own binaries only. Run it through `bench/perf.sh`, which builds
//! the release binaries first; `AGENTS.md` makes it a check before every merge.
//!
//! - [`workload`]: deterministic conversations, requests and SSE streams;
//! - [`instr`]: the retired user-space instruction counter the CPU gate is built on;
//! - [`load`]: N sessions resumed with T turns of history, then one live turn each;
//! - [`hot`]: request preparation, journal append and SSE decoding;
//! - [`report`]: the JSON report, the targets, the tolerance and the comparison;
//! - [`tool_block`]: the size of the block of tools a request sends;
//! - [`web`]: the memory of the web server, idle and per connected client;
//! - [`daemon`]: the memory of 50 sessions in the real daemon, against the 10 MiB target;
//! - [`alloc`]: the counting allocator both benches read.

pub mod alloc;
pub mod daemon;
pub mod friction;
pub mod hot;
pub mod instr;
pub mod load;
pub mod report;
pub mod tool_block;
pub mod tui;
pub mod web;
pub mod workload;
