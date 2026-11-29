//! `cargo bench -p tmrw-perf`: the hot paths under divan, for a quick look with its own
//! statistics. The guard (`bench/perf.sh`) times the same workloads itself; this file is not
//! what blocks a merge.

use divan::black_box;
use tmrw_perf::{hot, workload};
use tmrw_provider::bench;

fn main() {
    divan::main();
}

/// Request preparation by length of conversation.
#[divan::bench(args = [100, 1_000])]
fn prepare(bencher: divan::Bencher, turns: usize) {
    let request = workload::request(turns);
    bencher.bench_local(|| bench::prepare_body(black_box(&request), true));
}

/// One 3 KB message appended to a real journal.
#[divan::bench]
fn journal_append(bencher: divan::Bencher) {
    let journal = hot::JournalCase::new();
    bencher.bench_local(|| journal.append());
}

/// A whole assistant message delivered in network-sized chunks.
#[divan::bench]
fn sse_decode(bencher: divan::Bencher) {
    let sse = workload::sse_stream();
    bencher.bench_local(|| bench::decode_stream(black_box(&sse), 1_400));
}
