//! `cargo bench -p tmrw-perf`: the hot paths under divan, for a quick look with its own
//! statistics. The guard (`bench/perf.sh`) times the same workloads itself; this file is not
//! what blocks a merge.

use divan::black_box;
use tmrw_perf::{hot, workload};
use tmrw_provider::bench::{self, Adapter, Preparer};

fn main() {
    divan::main();
}

/// Request preparation by length of conversation.
#[divan::bench(args = [100, 1_000])]
fn prepare(bencher: divan::Bencher, turns: usize) {
    let request = workload::request(turns);
    let preparer = Preparer::new(Adapter::Anthropic);
    bencher.bench_local(|| preparer.prepare(black_box(&request)).bytes);
}

/// The request after another by length of conversation, which must not change its cost. The
/// guard times it for every adapter.
#[divan::bench(args = hot::NEXT_TURNS)]
fn next_request(bencher: divan::Bencher, turns: usize) {
    let mut next = hot::NextRequest::new(Adapter::Anthropic, turns);
    bencher.bench_local(|| next.prepare());
}

/// The same on a session that opens with frozen context, which the adapter rebuilds to mark it.
#[divan::bench(args = hot::NEXT_TURNS)]
fn next_request_frozen(bencher: divan::Bencher, turns: usize) {
    let mut next = hot::NextRequest::frozen(turns);
    bencher.bench_local(|| next.prepare());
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

/// `Glob` over a tree of 100 000 files, after the first call of the session.
#[divan::bench]
fn glob(bencher: divan::Bencher) {
    let glob = hot::GlobCase::new();
    bencher.bench_local(|| glob.find());
}

/// Masking the secrets of a 28 KB tool result that has none, then of one that has three.
#[divan::bench]
fn mask_secrets(bencher: divan::Bencher) {
    let mut mask = hot::MaskCase::new();
    bencher.bench_local(|| mask.clean());
}

#[divan::bench]
fn mask_three_secrets(bencher: divan::Bencher) {
    let mask = hot::MaskCase::new();
    bencher.bench_local(|| mask.three());
}
