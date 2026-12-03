//! The wire form of the `Event`s whose payload is plain data or a small structure, as clients receive them. A changed
//! shape fails here; `UPDATE_SNAPSHOT=1` rewrites `fixtures/events.json`.

use tmrw_core::{CompactTrigger, Event, SessionId, WaitingSession};
use tmrw_provider::{ErrorKind, StopReason, ToolContent, Usage};

fn session() -> SessionId {
    SessionId("s1".into())
}

fn events() -> Vec<Event> {
    vec![
        Event::TaskCreated {
            node: 1,
            kind: "task".into(),
            title: "t".into(),
        },
        Event::TaskStarted {
            node: 1,
            session_id: session(),
        },
        Event::TaskEstimated {
            session_id: session(),
            announcement: "a".into(),
            over_budget: false,
        },
        Event::TaskFinished {
            node: 1,
            success: true,
        },
        Event::TaskParked {
            node: 1,
            reason: "r".into(),
        },
        Event::TextDelta {
            session_id: session(),
            text: "x".into(),
        },
        Event::ThinkingDelta {
            session_id: session(),
            text: "x".into(),
        },
        Event::FastModeChanged {
            session_id: session(),
            on: true,
            loss: None,
        },
        Event::TurnStarted {
            session_id: session(),
            at: 5,
        },
        Event::ToolCall {
            session_id: session(),
            id: "c1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
        },
        Event::ToolProgress {
            session_id: session(),
            id: "c1".into(),
            lines: vec!["l".into()],
        },
        Event::TurnSnapshot {
            session_id: session(),
            snapshot: "abc".into(),
        },
        Event::ChapterAbandoned {
            session_id: session(),
            chapter: 2,
        },
        Event::Subtask {
            session_id: session(),
            message: "m".into(),
            is_error: false,
        },
        Event::HookWarning {
            session_id: session(),
            message: "m".into(),
        },
        Event::Waiting {
            session_id: session(),
            sessions: vec![WaitingSession::new("fix the parser".into(), 7)],
        },
        Event::BackgroundStopped {
            session_id: session(),
            count: 2,
        },
        Event::WorktreesCleaned {
            session_id: session(),
            count: 1,
        },
        Event::Commands {
            session_id: session(),
            entries: Vec::new(),
            error: None,
        },
        Event::Title {
            session_id: session(),
            title: None,
        },
        Event::History {
            session_id: session(),
            prompts: Vec::new(),
        },
        Event::Insights {
            session_id: session(),
            path: None,
            error: None,
        },
        Event::AsideAnswer {
            session_id: session(),
            question: "q".into(),
            answer: None,
        },
        Event::Recap {
            session_id: session(),
            recap: Some("r".into()),
            away: false,
        },
        Event::MessageStart {
            session_id: session(),
            usage: Usage::default(),
        },
        Event::ToolResult {
            session_id: session(),
            id: "c1".into(),
            content: ToolContent::Text("ok".into()),
            is_error: false,
            refusal: None,
            masked: 0,
        },
        Event::TurnEnd {
            session_id: session(),
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
        },
        Event::BackgroundResult {
            session_id: session(),
            id: "a".into(),
            content: ToolContent::Text("done".into()),
            is_error: false,
        },
        Event::Compacted {
            session_id: session(),
            trigger: CompactTrigger::Auto,
            tokens_before: 10,
            tokens_after: 5,
            usage: Usage::default(),
        },
        Event::Chapter {
            session_id: session(),
            chapter: 2,
            tokens_before: 10,
            tokens_after: 5,
            opaque: false,
        },
        Event::CompactionFailed {
            session_id: session(),
            kind: ErrorKind::Network,
            message: "m".into(),
        },
        Event::SubagentUsage {
            session_id: session(),
            model: "m".into(),
            usage: Usage::default(),
        },
        Event::WorktreeConflict {
            session_id: session(),
            file: "f".into(),
            first: "a".into(),
            second: "b".into(),
        },
        Event::Delivered {
            session_id: session(),
            text: "t".into(),
            delivery: tmrw_core::Delivery::Turn,
        },
        Event::AgentWritten {
            session_id: session(),
            id: "a".into(),
            error: None,
        },
    ]
}

#[test]
fn event_wire_shape_matches_its_snapshot() {
    let wire = serde_json::to_string_pretty(&events()).expect("events serialize") + "\n";
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/events.json");
    if std::env::var_os("UPDATE_SNAPSHOT").is_some() {
        std::fs::write(&path, &wire).expect("snapshot written");
    }
    let snapshot = std::fs::read_to_string(&path).expect("snapshot present");
    assert_eq!(wire, snapshot, "the Event wire shape changed");
}
