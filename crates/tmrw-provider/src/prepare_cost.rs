#![expect(
    unsafe_code,
    reason = "implementing `GlobalAlloc` is unsafe by contract; it only forwards to `System` and counts"
)]

//! What preparing a request costs, counted rather than timed: the messages it translates, the
//! parts of its body and the bytes it allocates, for every adapter and for histories of 100,
//! 1,000 and 10,000 turns. A request that follows another must cost what the new messages weigh,
//! whatever the length of the conversation, and a request on a fresh history must not hold much
//! more than the history itself.
//!
//! The counting allocator replaces the system one in the test binary; its counters belong to the
//! thread, so the tests, which run on a thread each, do not count one another.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use crate::bench::{Adapter, Preparer};
use crate::{ContentBlock, Message, Request, Role, SharedMessage, Transcript};

thread_local! {
    static LIVE: Cell<i64> = const { Cell::new(0) };
    static PEAK: Cell<i64> = const { Cell::new(0) };
    static ALLOCATED: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

fn grew(by: i64) {
    let live = LIVE.with(|live| {
        live.set(live.get() + by);
        live.get()
    });
    PEAK.with(|peak| peak.set(peak.get().max(live)));
    if by > 0 {
        ALLOCATED.with(|total| total.set(total.get() + by as u64));
    }
}

// SAFETY: every method forwards its arguments unchanged to `System`, which upholds the
// `GlobalAlloc` contract; the counters never touch the memory handed out.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: same layout, same contract as ours.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grew(layout.size() as i64);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        grew(-(layout.size() as i64));
        // SAFETY: `ptr` and `layout` come from a matching `alloc` of ours, so of `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr` and `layout` come from a matching `alloc` of ours, so of `System`.
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            grew(new_size as i64 - layout.size() as i64);
        }
        moved
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// What `work` allocated: the bytes it requested and how far the live bytes rose above where they
/// were when it started.
struct Measured<T> {
    value: T,
    allocated: u64,
    peak: i64,
}

fn measure<T>(work: impl FnOnce() -> T) -> Measured<T> {
    let start = LIVE.with(Cell::get);
    PEAK.with(|peak| peak.set(start));
    let before = ALLOCATED.with(Cell::get);
    let value = work();
    Measured {
        value,
        allocated: ALLOCATED.with(Cell::get) - before,
        peak: PEAK.with(Cell::get) - start,
    }
}

/// One turn: a prompt, a call, its result and the answer.
fn turn(at: usize) -> [SharedMessage; 4] {
    let id = format!("toolu_{at:08}");
    let words = |len: usize, salt: usize| -> String {
        (0..len)
            .map(|word| format!("w{}", (word * 31 + salt * 7) % 997))
            .collect::<Vec<_>>()
            .join(" ")
    };
    [
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: words(30, at),
            }],
        },
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text {
                    text: words(20, at + 1),
                },
                ContentBlock::ToolUse {
                    id: id.clone(),
                    name: "Read".into(),
                    input: serde_json::json!({ "file_path": format!("/src/{at}.rs") }),
                },
            ],
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                // A tool output of about 4 KB: the size of a file read or a command's output.
                content: words(800, at + 2).into(),
                is_error: false,
            }],
        },
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: words(60, at + 3),
            }],
        },
    ]
    .map(|message| SharedMessage::new(&message))
}

fn transcript(turns: usize) -> Transcript {
    (0..turns).flat_map(turn).collect()
}

fn request(messages: Transcript) -> Request {
    Request {
        model: "gemini-3-pro".into(),
        system: "Be brief.".into(),
        messages,
        max_tokens: 1024,
        ..Request::default()
    }
}

/// The bytes of the messages of `transcript` as the journal holds them.
fn history_bytes(transcript: &Transcript) -> usize {
    transcript
        .iter()
        .map(|message| message.content_json().len())
        .sum()
}

#[test]
fn a_request_on_a_fresh_history_holds_less_than_one_and_a_half_times_it() {
    for adapter in Adapter::ALL {
        let messages = transcript(1_000);
        let history = history_bytes(&messages) as i64;
        let request = request(messages);
        let preparer = Preparer::new(adapter);

        let cold = measure(|| preparer.prepare(&request));

        assert!(
            cold.peak * 2 < history * 3,
            "{adapter:?}: the request held {} bytes above a history of {history}",
            cold.peak
        );
    }
}

#[test]
fn the_request_after_another_costs_the_messages_added_not_the_conversation() {
    let preparers = Adapter::ALL.map(Preparer::new);
    let mut costs = vec![Vec::new(); preparers.len()];
    for turns in [100, 1_000, 10_000] {
        // The adapters keep their prefixes apart in one transcript, which they share.
        let base = transcript(turns);
        for (preparer, costs) in preparers.iter().zip(&mut costs) {
            let adapter = preparer.adapter();
            preparer.prepare(&request(base.clone()));
            // The session adds a turn, and the next request is made.
            let mut messages = base.clone();
            for message in turn(turns) {
                messages.push(message);
            }
            let next = request(messages);
            let warm = measure(|| preparer.prepare(&next));
            assert!(
                warm.value.assembled <= 4,
                "{adapter:?} at {turns} turns assembled {} messages for 4 new ones",
                warm.value.assembled
            );
            // A run kept from the request before is one part: the count grows with the logarithm
            // of the conversation, not with it.
            assert!(
                warm.value.parts <= 64,
                "{adapter:?} at {turns} turns made {} parts",
                warm.value.parts
            );
            costs.push(warm.allocated);
        }
    }
    for (preparer, costs) in preparers.iter().zip(&costs) {
        let (small, large) = (costs[0], costs[2]);
        assert!(
            large < small * 3,
            "{:?} allocates {small} bytes at 100 turns and {large} at 10,000",
            preparer.adapter()
        );
    }
}

/// The first message of a session, the frozen context: about 100 KB of text.
fn frozen_request(turns: usize) -> Request {
    let head = Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: (0..20_000)
                .map(|word| format!("c{}", word % 997))
                .collect::<Vec<_>>()
                .join(" "),
        }],
    };
    let mut messages: Transcript = std::iter::once(SharedMessage::new(&head)).collect();
    for message in (0..turns).flat_map(turn) {
        messages.push(message);
    }
    Request {
        frozen_head: true,
        ..request(messages)
    }
}

#[test]
fn the_frozen_head_is_read_once_for_the_life_of_the_session() {
    let first = frozen_request(10);
    let head = first
        .messages
        .first_user()
        .map(|(_, message)| message.clone());
    let head = head.expect("a first message");
    // A new preparer per request, as a new process would: only what the message keeps is shared.
    let cold = measure(|| Preparer::new(Adapter::Anthropic).prepare(&first));
    let warm = measure(|| Preparer::new(Adapter::Anthropic).prepare(&first));

    assert_eq!(cold.value.bytes, warm.value.bytes);
    assert!(
        warm.allocated < cold.allocated,
        "the second request allocated {} bytes, the first {} for a head of {}",
        warm.allocated,
        cold.allocated,
        head.content_json().len()
    );
}

#[test]
fn the_request_after_another_costs_the_same_with_a_frozen_head() {
    let preparer = Preparer::new(Adapter::Anthropic);
    let mut costs = Vec::new();
    for turns in [100, 1_000, 10_000] {
        let base = frozen_request(turns);
        preparer.prepare(&base);
        let mut next = base.clone();
        for message in turn(turns) {
            next.messages.push(message);
        }
        let warm = measure(|| preparer.prepare(&next));
        assert!(
            warm.value.assembled <= 5,
            "at {turns} turns assembled {} messages for 4 new ones",
            warm.value.assembled
        );
        costs.push(warm.allocated);
    }
    assert!(
        costs[2] < costs[0] * 3,
        "{} bytes at 100 turns, {} at 10,000",
        costs[0],
        costs[2]
    );
}

#[test]
fn a_request_repeated_assembles_nothing() {
    for adapter in Adapter::ALL {
        let preparer = Preparer::new(adapter);
        let request = request(transcript(1_000));
        let first = preparer.prepare(&request);
        let again = preparer.prepare(&request);
        assert_eq!(first.bytes, again.bytes, "{adapter:?}");
        assert_eq!(again.assembled, 0, "{adapter:?}");
    }
}

#[test]
fn consecutive_requests_share_the_bytes_of_the_history() {
    let mut messages = transcript(50);
    let preparer = Preparer::new(Adapter::Compat);
    let before = preparer.body(&request(messages.clone()));
    for message in turn(50) {
        messages.push(message);
    }
    let after = preparer.body(&request(messages));

    let sent: std::collections::HashSet<_> = after
        .chunks()
        .iter()
        .map(|piece| piece.as_ptr() as usize)
        .collect();
    let shared = before
        .chunks()
        .iter()
        .filter(|piece| piece.len() > 100)
        .filter(|piece| sent.contains(&(piece.as_ptr() as usize)))
        .count();
    assert!(shared > 100, "only {shared} large pieces are shared");
}

#[test]
fn no_request_pays_for_the_history_whatever_the_length_it_reaches() {
    // Where a list that merges its parts as it grows would copy the whole history: past 8,192
    // messages, one at a time.
    for adapter in Adapter::ALL {
        let preparer = Preparer::new(adapter);
        let mut messages = transcript(2_040);
        let mut costs = Vec::new();
        for at in 0..40 {
            preparer.prepare(&request(messages.clone()));
            messages.push(turn(at)[0].clone());
            let request = request(messages.clone());
            costs.push(measure(|| preparer.prepare(&request)).allocated);
        }
        costs.sort_unstable();
        let (median, worst) = (costs[costs.len() / 2], costs[costs.len() - 1]);
        assert!(
            worst < median * 2,
            "{adapter:?}: a request allocated {worst} bytes, the median is {median}"
        );
    }
}
