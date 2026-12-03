//! Every command of the core has its web gesture: an entry in `web/app/src/core/bindings.ts`.
//! A new variant of `Command` fails to compile in `tag` below until it is listed here, and this
//! test fails until bindings.ts names its gesture.

use tmrw_core::{Autocompact, Command, DiffScope};
use tmrw_provider::Effort;
use tmrw_tools::{Answer, ForkedSkill, Steering};

/// The `type` of `command` on the wire. Exhaustive: a new variant is a compile error here.
fn tag(command: &Command) -> &'static str {
    match command {
        Command::Prompt { .. } => "prompt",
        Command::Compact { .. } => "compact",
        Command::Interrupt => "interrupt",
        Command::Resume => "resume",
        Command::RunDeferred { .. } => "run_deferred",
        Command::Fork { .. } => "fork",
        Command::Subtask { .. } => "subtask",
        Command::StopBackground => "stop_background",
        Command::AgentView { .. } => "agent_view",
        Command::AgentWrite { .. } => "agent_write",
        Command::AgentStop { .. } => "agent_stop",
        Command::CleanWorktrees => "clean_worktrees",
        Command::Insights { .. } => "insights",
        Command::Title => "title",
        Command::History { .. } => "history",
        Command::Commands => "commands",
        Command::SkillShown { .. } => "skill_shown",
        Command::Aside { .. } => "aside",
        Command::Recap { .. } => "recap",
        Command::Enqueue { .. } => "enqueue",
        Command::Unqueue { .. } => "unqueue",
        Command::Autocompact { .. } => "autocompact",
        Command::Pin { .. } => "pin",
        Command::CompactPreview => "compact_preview",
        Command::Effort { .. } => "effort",
        Command::AutoEffort => "auto_effort",
        Command::Fast { .. } => "fast",
        Command::Context => "context",
        Command::Full => "full",
        Command::Permission { .. } => "permission",
        Command::Undo => "undo",
        Command::Redo => "redo",
        Command::Rewind { .. } => "rewind",
        Command::Diff { .. } => "diff",
        Command::Review { .. } => "review",
        Command::Revert { .. } => "revert",
        Command::Decide { .. } => "decide",
        Command::MissionView => "mission_view",
        Command::TaskPause { .. } => "task_pause",
        Command::TaskResume { .. } => "task_resume",
        Command::TaskStop { .. } => "task_stop",
    }
}

/// One command of each variant.
fn every() -> Vec<Command> {
    vec![
        Command::Prompt {
            text: "hi".into(),
            images: Vec::new(),
        },
        Command::Compact { instructions: None },
        Command::Interrupt,
        Command::Resume,
        Command::RunDeferred {
            id: "t1".into(),
            answered: Vec::new(),
        },
        Command::Fork {
            skill: ForkedSkill {
                typed: "/review".into(),
                agent: "general-purpose".into(),
                prompt: "review".into(),
                steering: Steering::default(),
            },
            queued: false,
        },
        Command::Subtask {
            task: "find the callers".into(),
        },
        Command::StopBackground,
        Command::AgentView { id: "a1".into() },
        Command::AgentWrite {
            id: "a1".into(),
            text: "go on".into(),
        },
        Command::AgentStop { id: "a1".into() },
        Command::CleanWorktrees,
        Command::Insights { days: 30 },
        Command::Title,
        Command::History { everywhere: false },
        Command::Commands,
        Command::SkillShown {
            name: "review".into(),
            shown: tmrw_core::SkillShown::NameOnly,
        },
        Command::Aside {
            question: "why?".into(),
        },
        Command::Recap { away: false },
        Command::Enqueue {
            text: "hi".into(),
            images: Vec::new(),
            after_turn: false,
            prepared: None,
            now: false,
        },
        Command::Unqueue { id: 1, to: None },
        Command::Autocompact {
            setting: Autocompact::On,
        },
        Command::Pin {
            text: "fact".into(),
        },
        Command::Effort {
            effort: Effort::High,
        },
        Command::AutoEffort,
        Command::CompactPreview,
        Command::Fast { on: true },
        Command::Context,
        Command::Full,
        Command::Permission {
            id: "p1".into(),
            answer: Answer::Allow,
        },
        Command::Undo,
        Command::Redo,
        Command::Rewind {
            back: 1,
            conversation: true,
            code_since: None,
        },
        Command::Diff {
            scope: DiffScope::Session,
        },
        Command::Review { snapshot: None },
        Command::Revert {
            path: "a.rs".into(),
            hunk: None,
            snapshot: None,
        },
        Command::Decide {
            id: "d1".into(),
            answer: serde_json::json!("A"),
        },
        Command::MissionView,
        Command::TaskPause { node: None },
        Command::TaskResume { node: Some(1) },
        Command::TaskStop { node: None },
    ]
}

#[test]
fn every_core_command_has_a_web_gesture() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../web/app/src/core/bindings.ts"
    );
    let bindings = std::fs::read_to_string(path).expect("web/app/src/core/bindings.ts");
    let mut missing = Vec::new();
    for command in every() {
        let tag = tag(&command);
        let wire = serde_json::to_value(&command).expect("a command serializes");
        assert_eq!(wire["type"], tag, "the tag of {command:?}");
        if !bindings.contains(&format!("\n  {tag}: ")) {
            missing.push(tag);
        }
    }
    assert!(
        missing.is_empty(),
        "no web gesture in bindings.ts for {missing:?}"
    );
}

/// The wire form of every `Command`, as `tmrw app-server` receives it in `session/command`.
/// A changed shape fails here; `UPDATE_SNAPSHOT=1` rewrites `fixtures/app-server-commands.json`.
#[test]
fn app_server_command_schema_matches_its_snapshot() {
    let wire = serde_json::to_string_pretty(&every()).expect("commands serialize") + "\n";
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/app-server-commands.json");
    if std::env::var_os("UPDATE_SNAPSHOT").is_some() {
        std::fs::write(&path, &wire).expect("snapshot written");
    }
    let snapshot = std::fs::read_to_string(&path).expect("snapshot present");
    assert_eq!(wire, snapshot, "the Command wire shape changed");
}
