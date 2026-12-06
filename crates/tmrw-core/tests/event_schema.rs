//! The wire form of the `Event`s whose payload is plain data or a small structure, as clients receive them. A changed
//! shape fails here; `UPDATE_SNAPSHOT=1` rewrites `fixtures/events.json`.

use tmrw_core::{
    AgentLine, CompactTrigger, DiffScope, Event, MissionNode, PromptStop, SessionId, SnapshotError,
    WaitingSession,
};
use tmrw_provider::{ContentBlock, ErrorKind, Message, Role, StopReason, ToolContent, Usage};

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
        Event::SubagentActivity {
            session_id: session(),
            id: "a1".into(),
            title: "Reading a file".into(),
            tool: "Read".into(),
        },
        Event::Progress {
            session_id: session(),
            progress: de(
                serde_json::json!({"trigger": "step", "done": [{"text": "a", "proof": "commit 1a2b3c4"}],
                "doing": ["b"], "agents": 1, "next": "c", "finished": 1, "total": 3,
                "eta_secs": 1200, "waiting": 1, "question": true}),
            ),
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

/// A payload built from its wire form: what it reads is what the snapshot checks it writes.
fn de<T: serde::de::DeserializeOwned>(wire: serde_json::Value) -> T {
    serde_json::from_value(wire).expect("the payload reads its wire form")
}

/// The variants that carry messages, reports, decisions and views of the task graph.
fn heavy() -> Vec<Event> {
    use serde_json::json;
    let decision = json!({
        "id": "d1", "session": "s1", "project": "/p", "kind": "escalation",
        "question": {"rung": "handoff", "model": "opus", "ticket": "#12", "brief": "b"},
        "recommendation": {"model": "opus", "handoff": true}, "reversible": false,
        "state": "pending", "created_at": 1, "updated_at": 1,
    });
    vec![
        Event::BlockDone {
            session_id: session(),
            block: ContentBlock::text("t"),
        },
        Event::AssistantMessage {
            session_id: session(),
            message: Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::text("t"),
                    de(
                        json!({"type": "tool_use", "id": "c1", "name": "Bash", "input": {"command": "ls"}}),
                    ),
                ],
            },
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            api_ms: 120,
            effort: None,
        },
        Event::ExecutorTurn {
            session_id: session(),
            executor: "codex".into(),
            model: "gpt".into(),
            cost_usd: Some(0.5),
        },
        Event::PermissionWithdrawn {
            session_id: session(),
            id: "p1".into(),
        },
        Event::InboundHeld {
            session_id: session(),
            id: "m1".into(),
            from: "peer".into(),
            preview: "hello".into(),
        },
        Event::DecisionParked {
            session_id: session(),
            decision: de(decision.clone()),
        },
        Event::DecisionSettled {
            session_id: session(),
            decision: de({
                let mut settled = decision;
                settled["state"] = json!("settled");
                settled["answer"] = json!({"choice": "Reprendre"});
                settled["settled_by"] = json!("person");
                settled
            }),
        },
        Event::PromptStopped {
            session_id: session(),
            message: "m".into(),
            stop: PromptStop::BlockedByHook {
                reason: Some("r".into()),
            },
        },
        Event::SkillForked {
            session_id: session(),
            report: "r".into(),
            is_error: false,
        },
        Event::Stagnation {
            session_id: session(),
            stuck: de(json!({"signal": "repeated_calls", "tool": "Bash", "steps": 3})),
        },
        Event::Plan {
            session_id: session(),
            steps: vec![
                de(
                    json!({"text": "read", "state": "done", "took": 4, "proofs": [{"kind": "commit", "sha": "1a2b3c4"}]}),
                ),
                de(json!({"text": "fix", "state": "running", "since": 9, "agent": "a1"})),
            ],
        },
        Event::Proof {
            session_id: session(),
            proof: de(
                json!({"kind": "check", "command": "cargo test", "exit_code": 0, "excerpt": "ok"}),
            ),
        },
        Event::Queue {
            session_id: session(),
            prompts: vec![de(json!({"id": 1, "text": "next", "after_turn": true}))],
        },
        Event::Undone {
            session_id: session(),
            undo: Err(SnapshotError::Unavailable),
        },
        Event::Rewound {
            session_id: session(),
            conversation: Ok(Some("text".into())),
            code: Some(Err(SnapshotError::Failed {
                message: "m".into(),
            })),
            head_moved: None,
        },
        Event::Diff {
            session_id: session(),
            scope: DiffScope::LastTurn,
            patch: Ok("--- a\n+++ b\n".into()),
        },
        Event::Review {
            session_id: session(),
            review: Err(SnapshotError::Unavailable),
            snapshot: Some("abc".into()),
        },
        Event::Interrupted {
            session_id: session(),
            interruption: de(
                json!({"edits": ["a.rs"], "results": 2, "cut": ["Bash"], "background": 1}),
            ),
        },
        Event::MissionView {
            session_id: session(),
            nodes: vec![MissionNode {
                node: 2,
                kind: "pr".into(),
                title: "t".into(),
                state: "running".into(),
                depends_on: vec![1],
                attempt: 1,
                cost_micro_usd: 5,
            }],
            error: None,
        },
        Event::AgentTranscript {
            session_id: session(),
            id: "a1".into(),
            lines: vec![AgentLine {
                role: "assistant".into(),
                text: "t".into(),
            }],
            running: true,
        },
        Event::Error {
            session_id: session(),
            kind: ErrorKind::RateLimited,
            message: "m".into(),
        },
        Event::BashEditDiff {
            session_id: session(),
            id: "c1".into(),
            diff: de(json!({"files": [], "moreFiles": 0, "changedFiles": ["a.rs"]})),
        },
        Event::CacheTurn {
            session_id: session(),
            turn: de(
                json!({"read": 10, "written": 2, "written_1h": 0, "input": 3,
                "miss": null, "idle_secs": 4, "reprocessed": 0}),
            ),
        },
        Event::ContextChanged {
            session_id: session(),
            change: de(json!({"type": "compact_preview", "total": 9, "kept": 3, "tokens": 1200})),
        },
        Event::AccountSwitch {
            session_id: session(),
            switch: de(json!({"provider": "anthropic", "from": "a", "to": "b", "reason": "quota"})),
        },
        Event::ModelFallback {
            session_id: session(),
            fallback: de(json!({"from": "opus", "to": "sonnet", "reason": "overloaded"})),
        },
        Event::Cost {
            session_id: session(),
            cost: de(json!({"spent_usd": 1.5, "limit_usd": 10.0})),
        },
        Event::Context {
            session_id: session(),
            report: tmrw_core::ContextReport::default(),
        },
        Event::Findings {
            session_id: session(),
            findings: de(
                json!({"findings": [{"file": "a.rs", "line": 3, "summary": "s",
                "failure_scenario": "f", "severity": "important"}], "level": "high"}),
            ),
        },
        Event::Checkout {
            session_id: session(),
            checkout: de(json!({"worktree": "/w", "branch": "b", "ahead": 2, "changed": 1})),
        },
    ]
}

#[test]
fn heavy_event_wire_shape_matches_its_snapshot() {
    let wire = serde_json::to_string_pretty(&heavy()).expect("events serialize") + "\n";
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/events-heavy.json");
    if std::env::var_os("UPDATE_SNAPSHOT").is_some() {
        std::fs::write(&path, &wire).expect("snapshot written");
    }
    let snapshot = std::fs::read_to_string(&path).expect("snapshot present");
    assert_eq!(wire, snapshot, "the Event wire shape changed");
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
