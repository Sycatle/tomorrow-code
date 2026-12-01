//! The engine against commands that answer as real hooks do. The messages are those of Claude
//! Code 2.1.330.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tmrw_policy::{Mode as PolicyMode, Source};

use super::*;

fn hooks(dir: &Path, settings: &[(Source, Value)]) -> Hooks {
    let mut set = HookSet::default();
    for (source, value) in settings {
        let warnings = set.add_settings(Origin::Settings(*source), value);
        assert!(warnings.is_empty(), "{warnings:?}");
    }
    let env = HookEnv {
        cwd: dir.to_path_buf(),
        project_dir: dir.to_path_buf(),
        spill_dir: dir.join("spill"),
    };
    Hooks::new(set, env, Policy::new(PolicyMode::Default, dir, None))
}

fn pre_tool_use(command: &str) -> Value {
    json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": command}]}]}})
}

fn common(dir: &Path) -> Common {
    Common {
        session_id: "s1".into(),
        transcript_path: None,
        cwd: dir.to_path_buf(),
        permission_mode: Some("default".into()),
    }
}

fn bash_call(dir: &Path, command: &str) -> Fire {
    Fire::new(HookEvent::PreToolUse, &common(dir))
        .tool_call("Bash", &json!({"command": command}))
        .field("tool_use_id", "toolu_1")
}

#[tokio::test]
async fn the_hook_reads_the_input_of_claude_code_on_stdin() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("input.json");
    let hooks = hooks(
        dir.path(),
        &[(
            Source::Project,
            pre_tool_use(&format!("cat > {}", out.display())),
        )],
    );
    let outcome = hooks.fire(bash_call(dir.path(), "npm test")).await;
    assert_eq!(outcome.ran(), 1);
    assert_eq!(outcome.tool_verdict(), ToolVerdict::None);
    let input: Value = serde_json::from_str(&std::fs::read_to_string(out).unwrap()).unwrap();
    assert_eq!(
        input,
        json!({
            "session_id": "s1",
            "transcript_path": "",
            "cwd": dir.path().display().to_string(),
            "permission_mode": "default",
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "npm test"},
            "tool_use_id": "toolu_1",
        })
    );
}

#[tokio::test]
async fn exit_2_denies_with_the_message_claude_code_gives_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let command = "echo 'Blocked: rm commands are not allowed' >&2; exit 2";
    let hooks = hooks(dir.path(), &[(Source::Project, pre_tool_use(command))]);
    let outcome = hooks.fire(bash_call(dir.path(), "rm -rf x")).await;
    assert_eq!(
        outcome.tool_verdict(),
        ToolVerdict::Deny(format!(
            "PreToolUse:Bash hook error: [{command}]: Blocked: rm commands are not allowed\n"
        ))
    );
}

#[tokio::test]
async fn a_json_deny_gives_its_reason_and_wins_over_ask_and_allow() {
    let dir = tempfile::tempdir().unwrap();
    let answer = |decision: &str| {
        let output = json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": decision,
            "permissionDecisionReason": format!("{decision} reason"),
        }});
        format!("echo '{output}'")
    };
    let settings = json!({"hooks": {"PreToolUse": [{"hooks": [
        {"command": answer("allow")},
        {"command": answer("deny")},
        {"command": answer("ask")},
    ]}]}});
    let hooks = hooks(dir.path(), &[(Source::User, settings)]);
    let outcome = hooks.fire(bash_call(dir.path(), "ls")).await;
    assert_eq!(
        outcome.tool_verdict(),
        ToolVerdict::Deny("PreToolUse:Bash hook error: deny reason".into())
    );

    let ask = json!({"hooks": {"PreToolUse": [{"hooks": [
        {"command": answer("allow")},
        {"command": answer("ask")},
    ]}]}});
    let hooks = super::tests::hooks(dir.path(), &[(Source::User, ask)]);
    let outcome = hooks.fire(bash_call(dir.path(), "ls")).await;
    assert_eq!(
        outcome.tool_verdict(),
        ToolVerdict::Ask("ask reason".into())
    );
}

#[tokio::test]
async fn updated_input_and_additional_context_come_back() {
    let dir = tempfile::tempdir().unwrap();
    let output = json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "allow",
        "updatedInput": {"command": "npm run lint"},
        "additionalContext": "Current environment: production.",
    }});
    let hooks = hooks(
        dir.path(),
        &[(Source::Project, pre_tool_use(&format!("echo '{output}'")))],
    );
    let outcome = hooks.fire(bash_call(dir.path(), "npm run lnt")).await;
    assert_eq!(outcome.tool_verdict(), ToolVerdict::Allow);
    assert_eq!(
        outcome.updated_input(),
        Some(&json!({"command": "npm run lint"}))
    );
    assert_eq!(
        outcome.reminders(),
        vec![
            "<system-reminder>\nPreToolUse:Bash hook additional context: Current environment: \
             production.\n</system-reminder>"
        ]
    );
}

#[tokio::test]
async fn the_matcher_and_the_if_condition_choose_the_hooks_that_run() {
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({"hooks": {"PreToolUse": [
        {"matcher": "Edit|Write", "hooks": [{"command": "exit 2"}]},
        {"matcher": "Bash", "hooks": [{"command": "echo no >&2; exit 2", "if": "Bash(rm *)"}]},
    ]}});
    let hooks = hooks(dir.path(), &[(Source::Project, settings)]);
    let safe = hooks.fire(bash_call(dir.path(), "npm test")).await;
    assert_eq!(safe.ran(), 0);
    let chained = hooks
        .fire(bash_call(dir.path(), "npm test && rm -rf build"))
        .await;
    assert!(matches!(chained.tool_verdict(), ToolVerdict::Deny(_)));
    let hidden = hooks.fire(bash_call(dir.path(), "echo $(rm -rf /)")).await;
    assert!(matches!(hidden.tool_verdict(), ToolVerdict::Deny(_)));
}

#[tokio::test]
async fn an_if_on_an_event_that_does_not_read_it_keeps_the_hook_from_running() {
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({"hooks": {"Stop": [{"hooks": [{"command": "exit 2", "if": "Bash"}]}]}});
    let hooks = hooks(dir.path(), &[(Source::Project, settings)]);
    let outcome = hooks
        .fire(Fire::new(HookEvent::Stop, &common(dir.path())))
        .await;
    assert_eq!(outcome.ran(), 0);
}

#[tokio::test]
async fn the_same_handler_in_two_settings_files_runs_once() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let settings = pre_tool_use(&format!("echo x >> {}", log.display()));
    let hooks = hooks(
        dir.path(),
        &[
            (Source::User, settings.clone()),
            (Source::Project, settings),
        ],
    );
    let outcome = hooks.fire(bash_call(dir.path(), "ls")).await;
    assert_eq!(outcome.ran(), 1);
    assert_eq!(std::fs::read_to_string(log).unwrap(), "x\n");
}

#[tokio::test]
async fn a_timed_out_hook_lets_the_call_through_unless_it_blocks_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let slow = |on_failure: &str| {
        json!({"hooks": {"PreToolUse": [{"hooks": [
            {"command": "sleep 5", "timeout": 0.2, "onFailure": on_failure}
        ]}]}})
    };
    let lenient = hooks(dir.path(), &[(Source::Project, slow("continue"))]);
    let outcome = lenient.fire(bash_call(dir.path(), "ls")).await;
    assert_eq!(outcome.tool_verdict(), ToolVerdict::None);

    let strict = hooks(dir.path(), &[(Source::Project, slow("block"))]);
    let started = std::time::Instant::now();
    let outcome = strict.fire(bash_call(dir.path(), "ls")).await;
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(
        outcome.tool_verdict(),
        ToolVerdict::Deny(
            "PreToolUse:Bash hook error: [sleep 5]: timed out; blocking because onFailure is \
             \"block\""
                .into()
        )
    );
}

#[tokio::test]
async fn disable_all_hooks_runs_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = hooks(
        dir.path(),
        &[
            (Source::Project, pre_tool_use("exit 2")),
            (Source::Local, json!({"disableAllHooks": true})),
        ],
    );
    assert!(!hooks.listens(HookEvent::PreToolUse));
    assert_eq!(hooks.fire(bash_call(dir.path(), "ls")).await.ran(), 0);
}

#[tokio::test]
async fn a_post_tool_use_block_and_exit_2_reach_the_model_as_reminders() {
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({"hooks": {"PostToolUse": [{"matcher": "Write", "hooks": [
        {"command": "echo '{\"decision\":\"block\",\"reason\":\"Run the formatter\"}'"},
        {"command": "echo 'lint failed' >&2; exit 2"},
    ]}]}});
    let hooks = hooks(dir.path(), &[(Source::Project, settings)]);
    let fire = Fire::new(HookEvent::PostToolUse, &common(dir.path()))
        .tool_call("Write", &json!({"file_path": "/a"}));
    let outcome = hooks.fire(fire).await;
    let first = "echo '{\"decision\":\"block\",\"reason\":\"Run the formatter\"}'";
    assert_eq!(
        outcome.reminders(),
        vec![
            format!(
                "<system-reminder>\nPostToolUse:Write hook blocking error from command: \
                 \"{first}\": Run the formatter\n</system-reminder>"
            ),
            "<system-reminder>\nPostToolUse:Write hook blocking error from command: \"echo \
             'lint failed' >&2; exit 2\": [echo 'lint failed' >&2; exit 2]: lint failed\n\n\
             </system-reminder>"
                .to_owned(),
        ]
    );
}

#[tokio::test]
async fn a_permission_request_hook_answers_in_place_of_the_person() {
    let dir = tempfile::tempdir().unwrap();
    let output = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {
        "behavior": "allow",
        "updatedInput": {"command": "npm run lint"},
        "updatedPermissions": [{"type": "setMode", "mode": "acceptEdits", "destination": "session"}],
    }}});
    let settings = json!({"hooks": {"PermissionRequest": [{"matcher": "Bash", "hooks": [
        {"command": format!("echo '{output}'")},
    ]}]}});
    let hooks = hooks(dir.path(), &[(Source::Project, settings)]);
    let fire = Fire::new(HookEvent::PermissionRequest, &common(dir.path()))
        .tool_call("Bash", &json!({"command": "npm run lnt"}));
    let outcome = hooks.fire(fire).await;
    assert_eq!(
        outcome.request_verdict(),
        Some(&RequestVerdict::Allow {
            updated_input: Some(json!({"command": "npm run lint"})),
            updated_permissions: vec![PermissionUpdate::SetMode("acceptEdits".into())],
        })
    );
}
