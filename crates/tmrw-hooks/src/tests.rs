//! The engine against commands that answer as real hooks do. The messages are those of Claude
//! Code 2.1.330.

use std::path::Path;
use std::sync::Arc;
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
        transcript: None,
        titles: None,
        env_file: None,
        mode: Some(Arc::new(Default)),
        stop_continuations: STOP_CONTINUATIONS,
        judge: None,
        mcp: None,
        observer: None,
        network: None,
    };
    Hooks::new(set, env, Policy::new(PolicyMode::Default, dir, None))
}

fn pre_tool_use(command: &str) -> Value {
    json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": command}]}]}})
}

/// The `default` permission mode.
struct Default;

impl ModeSource for Default {
    fn permission_mode(&self, _conversation: Option<&str>) -> &'static str {
        "default"
    }
}

fn bash_call(command: &str) -> Fire {
    Fire::new(HookEvent::PreToolUse, "s1")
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
    let outcome = hooks.fire(bash_call("npm test")).await;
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
    let outcome = hooks.fire(bash_call("rm -rf x")).await;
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
    let outcome = hooks.fire(bash_call("ls")).await;
    assert_eq!(
        outcome.tool_verdict(),
        ToolVerdict::Deny("PreToolUse:Bash hook error: deny reason".into())
    );

    let ask = json!({"hooks": {"PreToolUse": [{"hooks": [
        {"command": answer("allow")},
        {"command": answer("ask")},
    ]}]}});
    let hooks = super::tests::hooks(dir.path(), &[(Source::User, ask)]);
    let outcome = hooks.fire(bash_call("ls")).await;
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
    let outcome = hooks.fire(bash_call("npm run lnt")).await;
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
    let safe = hooks.fire(bash_call("npm test")).await;
    assert_eq!(safe.ran(), 0);
    let chained = hooks.fire(bash_call("npm test && rm -rf build")).await;
    assert!(matches!(chained.tool_verdict(), ToolVerdict::Deny(_)));
    let hidden = hooks.fire(bash_call("echo $(rm -rf /)")).await;
    assert!(matches!(hidden.tool_verdict(), ToolVerdict::Deny(_)));
}

#[tokio::test]
async fn an_if_on_an_event_that_does_not_read_it_keeps_the_hook_from_running() {
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({"hooks": {"Stop": [{"hooks": [{"command": "exit 2", "if": "Bash"}]}]}});
    let hooks = hooks(dir.path(), &[(Source::Project, settings)]);
    let outcome = hooks.fire(Fire::new(HookEvent::Stop, "s1")).await;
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
    let outcome = hooks.fire(bash_call("ls")).await;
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
    let outcome = lenient.fire(bash_call("ls")).await;
    assert_eq!(outcome.tool_verdict(), ToolVerdict::None);

    let strict = hooks(dir.path(), &[(Source::Project, slow("block"))]);
    let started = std::time::Instant::now();
    let outcome = strict.fire(bash_call("ls")).await;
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
    assert_eq!(hooks.fire(bash_call("ls")).await.ran(), 0);
}

#[tokio::test]
async fn a_post_tool_use_block_and_exit_2_reach_the_model_as_reminders() {
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({"hooks": {"PostToolUse": [{"matcher": "Write", "hooks": [
        {"command": "echo '{\"decision\":\"block\",\"reason\":\"Run the formatter\"}'"},
        {"command": "echo 'lint failed' >&2; exit 2"},
    ]}]}});
    let hooks = hooks(dir.path(), &[(Source::Project, settings)]);
    let fire =
        Fire::new(HookEvent::PostToolUse, "s1").tool_call("Write", &json!({"file_path": "/a"}));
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
    let fire = Fire::new(HookEvent::PermissionRequest, "s1")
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

// --- HTTP and model hooks ---------------------------------------------------------------------

/// A server that answers every request with `status` and `body`, and keeps what it received.
async fn server(status: u16, body: &'static str) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    let received = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = received.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            // Headers, then a body of `content-length` bytes.
            loop {
                let read = socket.read(&mut chunk).await.unwrap_or(0);
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request).into_owned();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .map(str::to_owned)
                        })
                        .and_then(|length| length.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length || read == 0 {
                        break;
                    }
                }
                if read == 0 {
                    break;
                }
            }
            kept.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request).into_owned());
            let answer = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    (url, received)
}

#[tokio::test]
async fn an_http_hook_posts_the_event_and_its_json_body_decides() {
    let dir = tempfile::tempdir().unwrap();
    let (url, received) = server(
        200,
        r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"not here"}}"#,
    )
    .await;
    let settings = json!({"hooks": {"PreToolUse": [{"hooks": [{
        "type": "http", "url": url,
        "headers": {"Authorization": "Bearer $PATH", "X-Other": "$HOME"},
        "allowedEnvVars": ["PATH"],
    }]}]}});
    let hooks = hooks(dir.path(), &[(Source::User, settings)]);
    let outcome = hooks.fire(bash_call("rm -rf x")).await;
    assert_eq!(
        outcome.tool_verdict(),
        ToolVerdict::Deny("PreToolUse:Bash hook error: not here".into())
    );
    let request = received.lock().unwrap().remove(0);
    assert!(request.starts_with("POST /hook"), "{request}");
    let lower = request.to_ascii_lowercase();
    assert!(
        lower.contains("content-type: application/json"),
        "{request}"
    );
    let path = std::env::var("PATH").unwrap();
    assert!(request.contains(&format!("Bearer {path}")), "{request}");
    assert!(
        lower.contains("x-other: \r\n"),
        "an unlisted variable reads empty: {request}"
    );
    assert!(
        request.contains("\"tool_input\":{\"command\":\"rm -rf x\"}"),
        "{request}"
    );
}

#[tokio::test]
async fn an_http_error_lets_the_call_through_unless_the_hook_blocks_on_failure() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _) = server(500, "oops").await;
    let hook = |on_failure: &str| json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "http", "url": url, "onFailure": on_failure}]}]}});
    let lenient = hooks(dir.path(), &[(Source::User, hook("continue"))]);
    assert_eq!(
        lenient.fire(bash_call("ls")).await.tool_verdict(),
        ToolVerdict::None
    );
    let strict = hooks(dir.path(), &[(Source::User, hook("block"))]);
    let ToolVerdict::Deny(message) = strict.fire(bash_call("ls")).await.tool_verdict() else {
        panic!("blocks");
    };
    assert!(
        message.contains("blocking because onFailure is \"block\""),
        "{message}"
    );
    assert!(message.contains("HTTP 500"), "{message}");

    let (url, _) = server(200, "plain text").await;
    let text = json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "http", "url": url, "onFailure": "block"}]}]}});
    let strict = hooks(dir.path(), &[(Source::User, text)]);
    assert!(matches!(
        strict.fire(bash_call("ls")).await.tool_verdict(),
        ToolVerdict::Deny(_)
    ));
}

#[tokio::test]
async fn allowed_http_hook_urls_keep_a_hook_from_an_unlisted_url() {
    let dir = tempfile::tempdir().unwrap();
    let (url, received) = server(200, "").await;
    let settings = json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "http", "url": url}]}]}});
    let hooks = hooks(
        dir.path(),
        &[
            (
                Source::User,
                json!({"allowedHttpHookUrls": ["https://hooks.example.com/*"]}),
            ),
            (Source::Project, settings),
        ],
    );
    assert_eq!(hooks.fire(bash_call("ls")).await.ran(), 0);
    assert!(received.lock().unwrap().is_empty());
}

/// Answers every judgement with `answer`, and keeps them.
struct Fixed {
    answer: Result<String, String>,
    asked: std::sync::Mutex<Vec<Judgement>>,
}

impl Judge for Fixed {
    fn judge(
        &self,
        judgement: Judgement,
    ) -> futures::future::BoxFuture<'static, Result<String, String>> {
        self.asked.lock().unwrap().push(judgement);
        let answer = self.answer.clone();
        Box::pin(async move { answer })
    }
}

fn judged(dir: &Path, settings: Value, answer: &str) -> (Hooks, Arc<Fixed>) {
    let judge = Arc::new(Fixed {
        answer: Ok(answer.to_owned()),
        asked: std::sync::Mutex::default(),
    });
    let mut set = HookSet::default();
    assert!(
        set.add_settings(Origin::Settings(Source::User), &settings)
            .is_empty()
    );
    let env = HookEnv {
        cwd: dir.to_path_buf(),
        project_dir: dir.to_path_buf(),
        spill_dir: dir.join("spill"),
        transcript: None,
        titles: None,
        env_file: None,
        mode: None,
        stop_continuations: STOP_CONTINUATIONS,
        judge: Some(judge.clone()),
        mcp: None,
        observer: None,
        network: None,
    };
    let hooks = Hooks::new(set, env, Policy::new(PolicyMode::Default, dir, None));
    (hooks, judge)
}

#[tokio::test]
async fn a_prompt_hook_asks_the_model_and_its_no_denies_with_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let prompt = "Block commands that delete files: $ARGUMENTS";
    let settings = json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "prompt", "prompt": prompt, "model": "small"}]}]}});
    let (hooks, judge) = judged(
        dir.path(),
        settings,
        "{\"ok\": false, \"reason\": \"rm deletes files\"}",
    );
    let outcome = hooks.fire(bash_call("rm -rf x")).await;
    assert_eq!(
        outcome.tool_verdict(),
        ToolVerdict::Deny(format!(
            "PreToolUse:Bash hook error: [{prompt}]: rm deletes files"
        ))
    );
    let asked = judge.asked.lock().unwrap().remove(0);
    assert!(
        asked
            .prompt
            .starts_with("Block commands that delete files: {")
    );
    assert!(asked.prompt.contains("\"command\":\"rm -rf x\""));
    assert_eq!(asked.model.as_deref(), Some("small"));
    assert!(!asked.investigate);
    assert_eq!(asked.session, "s1");
}

#[tokio::test]
async fn an_ok_verdict_passes_and_an_impossible_one_lets_a_stop_through() {
    let dir = tempfile::tempdir().unwrap();
    let pre =
        json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "prompt", "prompt": "Safe?"}]}]}});
    let (hooks, _) = judged(dir.path(), pre, "Sure. {\"ok\": true}");
    assert_eq!(
        hooks.fire(bash_call("ls")).await.tool_verdict(),
        ToolVerdict::None
    );

    let stop =
        json!({"hooks": {"Stop": [{"hooks": [{"type": "agent", "prompt": "All tests pass"}]}]}});
    let (hooks, judge) = judged(
        dir.path(),
        stop,
        "{\"ok\": false, \"reason\": \"no test suite\", \"impossible\": true}",
    );
    let outcome = hooks.fire(Fire::new(HookEvent::Stop, "s1")).await;
    assert_eq!(outcome.stop_feedback(), None);
    assert!(judge.asked.lock().unwrap()[0].investigate);
}

#[test]
fn a_model_hook_on_an_event_that_does_not_run_it_is_told_at_load() {
    let mut set = HookSet::default();
    let warnings = set.add_settings(
        Origin::Settings(Source::User),
        &json!({"hooks": {
            "SessionStart": [{"hooks": [{"type": "prompt", "prompt": "x"}]}],
            "PermissionRequest": [{"hooks": [{"type": "agent", "prompt": "x"}]}],
            "Stop": [{"hooks": [{"type": "agent", "prompt": "x"}]}],
        }}),
    );
    assert_eq!(
        warnings,
        [
            "hooks.PermissionRequest: agent hooks do not run on PermissionRequest. Use a \
             command-type hook instead",
            "hooks.SessionStart: prompt hooks do not run on SessionStart. Use a command-type \
             hook instead",
        ]
    );
}

#[tokio::test]
async fn an_http_redirect_is_no_answer_and_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let (target, reached) = server(200, "").await;
    let redirect: &'static str = Box::leak(target.into_boxed_str());
    let url = redirect_server(redirect).await;
    let settings = json!({"hooks": {"PreToolUse": [{"hooks": [{"type": "http", "url": url, "onFailure": "block"}]}]}});
    let hooks = hooks(dir.path(), &[(Source::User, settings)]);
    let ToolVerdict::Deny(message) = hooks.fire(bash_call("ls")).await.tool_verdict() else {
        panic!("a 307 is a failure");
    };
    assert!(message.contains("HTTP 307"), "{message}");
    assert!(
        reached.lock().unwrap().is_empty(),
        "the redirect was not followed"
    );
}

/// A server that answers every request with a 307 towards `location`.
async fn redirect_server(location: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut chunk = [0; 4096];
            let _ = socket.read(&mut chunk).await;
            let answer = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    url
}

#[tokio::test]
async fn a_pre_tool_use_model_hook_that_cannot_judge_blocks_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let judge = Arc::new(Fixed {
        answer: Err("model unavailable".into()),
        asked: std::sync::Mutex::default(),
    });
    let mut set = HookSet::default();
    let settings = json!({"hooks": {
        "PreToolUse": [{"hooks": [{"type": "prompt", "prompt": "Safe?"}]}],
        "PostToolUse": [{"hooks": [{"type": "prompt", "prompt": "Fine?"}]}],
    }});
    assert!(
        set.add_settings(Origin::Settings(Source::User), &settings)
            .is_empty()
    );
    let env = HookEnv {
        cwd: dir.path().to_path_buf(),
        project_dir: dir.path().to_path_buf(),
        spill_dir: dir.path().join("spill"),
        transcript: None,
        titles: None,
        env_file: None,
        mode: None,
        stop_continuations: STOP_CONTINUATIONS,
        judge: Some(judge),
        mcp: None,
        observer: None,
        network: None,
    };
    let hooks = Hooks::new(set, env, Policy::new(PolicyMode::Default, dir.path(), None));
    assert_eq!(
        hooks.fire(bash_call("ls")).await.tool_verdict(),
        ToolVerdict::Deny(
            "PreToolUse:Bash hook error: [Safe?]: Blocked: the hook could not check this call, \
             and a retry is blocked the same way. model unavailable"
                .into()
        )
    );
    // Elsewhere a hook that cannot judge is a non-blocking error.
    let post = Fire::new(HookEvent::PostToolUse, "s1").tool_call("Bash", &json!({}));
    assert!(hooks.fire(post).await.reminders().is_empty());
}

#[tokio::test]
async fn a_stop_model_hook_judges_the_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let stop =
        json!({"hooks": {"Stop": [{"hooks": [{"type": "prompt", "prompt": "All tests pass"}]}]}});
    let (hooks, judge) = judged(
        dir.path(),
        stop,
        "{\"ok\": true, \"reason\": \"they pass\"}",
    );
    assert!(hooks.wants_transcript(HookEvent::Stop));
    let fire = Fire::new(HookEvent::Stop, "s1").transcript("User: run the tests".into());
    hooks.fire(fire).await;
    let asked = judge.asked.lock().unwrap().remove(0);
    assert_eq!(asked.transcript.as_deref(), Some("User: run the tests"));
    assert!(asked.prompt.starts_with(
        "Based on the conversation transcript above, has the following stopping condition been \
         satisfied? Answer based on transcript evidence only.\nCondition: All tests pass"
    ));
    assert!(
        asked
            .system
            .starts_with("You are evaluating a stop-condition hook in Claude Code.")
    );
}

#[tokio::test]
async fn a_pre_compact_instruction_over_the_limit_is_cut_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({"hooks": {"PreCompact": [{"hooks": [
        {"command": "head -c 10005 /dev/zero | tr '\\0' k"}
    ]}]}});
    let hooks = hooks(dir.path(), &[(Source::User, settings)]);
    let outcome = hooks
        .fire(Fire::new(HookEvent::PreCompact, "s1").target("manual"))
        .await;
    let instructions = outcome.compaction_instructions();
    assert_eq!(instructions.len(), 1);
    assert!(instructions[0].starts_with(&"k".repeat(10_000)));
    assert!(
        instructions[0].ends_with("(output cut: 5 characters is over the limit)"),
        "{}",
        &instructions[0][10_000..]
    );
}

/// Hooks with none of their own, ready for those of skills and agents.
fn scoped_only(dir: &Path) -> Hooks {
    let mut set = HookSet::default();
    set.expect_scoped();
    let env = HookEnv {
        cwd: dir.to_path_buf(),
        project_dir: dir.to_path_buf(),
        spill_dir: dir.join("spill"),
        transcript: None,
        titles: None,
        env_file: None,
        mode: None,
        stop_continuations: STOP_CONTINUATIONS,
        judge: None,
        mcp: None,
        observer: None,
        network: None,
    };
    Hooks::new(set, env, Policy::new(PolicyMode::Default, dir, None))
}

#[tokio::test]
async fn a_skill_s_hooks_run_in_its_conversation_only_and_a_once_hook_once() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let hooks = scoped_only(dir.path());
    let frontmatter = json!({"PreToolUse": [{"matcher": "Bash", "hooks": [
        {"command": format!("echo every >> {}", log.display())},
        {"command": format!("echo once >> {}", log.display()), "once": true},
    ]}]});
    let mut set = HookSet::default();
    assert!(
        set.add_frontmatter(Origin::Skill("guard".into()), &frontmatter)
            .is_empty()
    );
    assert!(!hooks.listens(HookEvent::PreToolUse));
    hooks.scope("main", set.clone());
    // Invoked twice: the hooks are not doubled.
    hooks.scope("main", set);
    assert!(hooks.listens(HookEvent::PreToolUse));

    assert_eq!(
        hooks.fire(bash_call("ls")).await.ran(),
        0,
        "no scope, no hook"
    );
    assert_eq!(hooks.fire(bash_call("ls").scope("agent-1")).await.ran(), 0);
    assert_eq!(hooks.fire(bash_call("ls").scope("main")).await.ran(), 2);
    assert_eq!(hooks.fire(bash_call("ls").scope("main")).await.ran(), 1);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "every\nonce\nevery\n"
    );
}

#[tokio::test]
async fn an_agent_s_stop_hooks_are_subagent_stop_ones_and_end_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = scoped_only(dir.path());
    let frontmatter = json!({"Stop": [{"hooks": [{"command": "true", "once": true}]}]});
    let mut set = HookSet::default();
    assert!(
        set.add_frontmatter(Origin::Agent("checker".into()), &frontmatter)
            .is_empty()
    );
    hooks.scope("agent-1", set);
    assert!(!hooks.listens(HookEvent::Stop));
    assert!(hooks.listens(HookEvent::SubagentStop));
    let stop = || Fire::new(HookEvent::SubagentStop, "s1").scope("agent-1");
    assert_eq!(hooks.fire(stop()).await.ran(), 1);
    // `once` is for skills only.
    assert_eq!(hooks.fire(stop()).await.ran(), 1);
    hooks.unscope("agent-1");
    assert!(!hooks.listens(HookEvent::SubagentStop));
    assert_eq!(hooks.fire(stop()).await.ran(), 0);
}

fn model_switch(to: &str) -> Fire {
    Fire::new(HookEvent::PreModelSwitch, "s1")
        .target(to)
        .field("to_model", to)
}

#[tokio::test]
async fn pre_model_switch_reads_the_decisions_of_pre_tool_use_but_defer() {
    let dir = tempfile::tempdir().unwrap();
    let answer = |decision: &str| {
        let output = json!({"hookSpecificOutput": {
            "hookEventName": "PreModelSwitch",
            "permissionDecision": decision,
            "permissionDecisionReason": format!("{decision} reason"),
        }});
        format!("echo '{output}'")
    };
    let settings = |commands: &[String]| {
        let hooks = commands
            .iter()
            .map(|command| json!({"command": command}))
            .collect::<Vec<_>>();
        json!({"hooks": {"PreModelSwitch": [{"matcher": "claude-opus-4-6", "hooks": hooks}]}})
    };
    let fire = |settings: Value| {
        let hooks = hooks(dir.path(), &[(Source::User, settings)]);
        async move { hooks.fire(model_switch("claude-opus-4-6")).await }
    };

    let outcome = fire(settings(&[answer("allow"), answer("ask")])).await;
    assert_eq!(
        outcome.switch_verdict(),
        SwitchVerdict::Ask(Some("ask reason".into()))
    );
    let outcome = fire(settings(&[answer("ask"), answer("deny")])).await;
    assert_eq!(
        outcome.switch_verdict(),
        SwitchVerdict::Block("deny reason".into())
    );
    let command = "echo 'Opus 4.6 is retired.' >&2; exit 2".to_owned();
    let outcome = fire(settings(std::slice::from_ref(&command))).await;
    assert_eq!(
        outcome.switch_verdict(),
        SwitchVerdict::Block(format!("[{command}]: Opus 4.6 is retired.\n"))
    );
    // `defer` is no decision of this event: the output fails validation, and the switch goes on.
    let outcome = fire(settings(&[answer("defer")])).await;
    assert_eq!(outcome.switch_verdict(), SwitchVerdict::Proceed);
    // Another model is not matched.
    let hooks = hooks(dir.path(), &[(Source::User, settings(&[answer("deny")]))]);
    let outcome = hooks.fire(model_switch("claude-opus-5-5")).await;
    assert_eq!(outcome.switch_verdict(), SwitchVerdict::Proceed);
}

#[tokio::test]
async fn a_pre_model_switch_hook_that_does_not_answer_in_time_blocks_the_switch() {
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({"hooks": {"PreModelSwitch": [{"hooks": [
        {"command": "sleep 5", "timeout": 0.2}
    ]}]}});
    let hooks = hooks(dir.path(), &[(Source::User, settings)]);
    let outcome = hooks.fire(model_switch("claude-opus-5-5")).await;
    assert_eq!(
        outcome.switch_verdict(),
        SwitchVerdict::Block(
            "PreModelSwitch hook sleep 5 did not respond before its timeout".into()
        )
    );
}

#[tokio::test]
async fn task_hooks_that_refuse_give_one_feedback_each() {
    let dir = tempfile::tempdir().unwrap();
    let block = json!({"decision": "block", "reason": "No ticket number"});
    let settings = json!({"hooks": {"TaskCreated": [{"matcher": "ignored", "hooks": [
        {"command": "echo 'Use the format [TICKET-1] subject' >&2; exit 2"},
        {"command": format!("echo '{block}'")},
        {"command": "true"},
    ]}]}});
    let hooks = hooks(dir.path(), &[(Source::User, settings)]);
    let outcome = hooks
        .fire(Fire::new(HookEvent::TaskCreated, "s1").field("task_id", "1"))
        .await;
    assert_eq!(
        outcome.block_feedback().as_deref(),
        Some(
            "TaskCreated hook feedback:\n[echo 'Use the format [TICKET-1] subject' >&2; exit 2]: \
             Use the format [TICKET-1] subject\n\nTaskCreated hook feedback:\n[echo \
             '{\"decision\":\"block\",\"reason\":\"No ticket number\"}']: No ticket number"
        )
    );
}

#[tokio::test]
async fn file_changed_watches_the_names_of_its_matchers_and_the_watch_paths_hooks_give() {
    let dir = tempfile::tempdir().unwrap();
    let given = json!({"hookSpecificOutput": {
        "hookEventName": "SessionStart",
        "watchPaths": ["/etc/hosts", "relative.txt"],
    }});
    let settings = json!({"hooks": {
        "FileChanged": [
            {"matcher": ".envrc|.env", "hooks": [{"command": "true"}]},
            {"matcher": "Makefile", "hooks": [{"command": "true"}]},
            {"hooks": [{"command": "true"}]},
        ],
        "SessionStart": [{"hooks": [{"command": format!("echo '{given}'")}]}],
    }});
    let hooks = hooks(dir.path(), &[(Source::User, settings)]);
    let named = [".envrc", ".env", "Makefile"].map(|name| dir.path().join(name));
    assert_eq!(hooks.watched_files(), named);

    hooks
        .fire(Fire::new(HookEvent::SessionStart, "s1").target("startup"))
        .await;
    let mut all = named.to_vec();
    all.push("/etc/hosts".into());
    assert_eq!(hooks.watched_files(), all, "a relative path is left out");

    // An empty list clears what hooks gave.
    let cleared = json!({"hookSpecificOutput": {"hookEventName": "CwdChanged", "watchPaths": []}});
    let settings = json!({"hooks": {
        "FileChanged": [{"matcher": "Makefile", "hooks": [{"command": "true"}]}],
        "CwdChanged": [{"hooks": [{"command": format!("echo '{cleared}'")}]}],
    }});
    let hooks = self::hooks(dir.path(), &[(Source::User, settings)]);
    hooks.fire(Fire::new(HookEvent::CwdChanged, "s1")).await;
    assert_eq!(hooks.watched_files(), [dir.path().join("Makefile")]);
}

#[tokio::test]
async fn watch_paths_that_are_not_strings_fail_validation() {
    let dir = tempfile::tempdir().unwrap();
    let given =
        json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "watchPaths": "/a"}});
    let settings = json!({"hooks": {
        "FileChanged": [{"hooks": [{"command": "true"}]}],
        "SessionStart": [{"hooks": [{"command": format!("echo '{given}'")}]}],
    }});
    let hooks = hooks(dir.path(), &[(Source::User, settings)]);
    hooks
        .fire(Fire::new(HookEvent::SessionStart, "s1").target("startup"))
        .await;
    assert!(hooks.watched_files().is_empty());
}

/// Inputs recorded from a real `claude` (2.1.332, the nearest to 2.1.330 installed), one per event.
const RECORDED: &[(&str, &str)] = &[
    (
        "SessionStart",
        include_str!("../fixtures/claude/SessionStart.json"),
    ),
    (
        "UserPromptSubmit",
        include_str!("../fixtures/claude/UserPromptSubmit.json"),
    ),
    (
        "PreToolUse",
        include_str!("../fixtures/claude/PreToolUse.json"),
    ),
    (
        "PermissionRequest",
        include_str!("../fixtures/claude/PermissionRequest.json"),
    ),
    (
        "PostToolUse",
        include_str!("../fixtures/claude/PostToolUse.json"),
    ),
    (
        "PostToolBatch",
        include_str!("../fixtures/claude/PostToolBatch.json"),
    ),
    (
        "SubagentStart",
        include_str!("../fixtures/claude/SubagentStart.json"),
    ),
    (
        "SubagentStop",
        include_str!("../fixtures/claude/SubagentStop.json"),
    ),
    ("Stop", include_str!("../fixtures/claude/Stop.json")),
    (
        "SessionEnd",
        include_str!("../fixtures/claude/SessionEnd.json"),
    ),
    (
        "InstructionsLoaded",
        include_str!("../fixtures/claude/InstructionsLoaded.json"),
    ),
    (
        "PostToolUseFailure",
        include_str!("../fixtures/claude/PostToolUseFailure.json"),
    ),
    (
        "UserPromptExpansion",
        include_str!("../fixtures/claude/UserPromptExpansion.json"),
    ),
    (
        "CwdChanged",
        include_str!("../fixtures/claude/CwdChanged.json"),
    ),
    (
        "FileChanged",
        include_str!("../fixtures/claude/FileChanged.json"),
    ),
    (
        "Elicitation",
        include_str!("../fixtures/claude/Elicitation.json"),
    ),
    (
        "ElicitationResult",
        include_str!("../fixtures/claude/ElicitationResult.json"),
    ),
    (
        "Notification",
        include_str!("../fixtures/claude/Notification.json"),
    ),
    (
        "TaskCreated",
        include_str!("../fixtures/claude/TaskCreated.json"),
    ),
    (
        "TaskCompleted",
        include_str!("../fixtures/claude/TaskCompleted.json"),
    ),
    (
        "WorktreeCreate",
        include_str!("../fixtures/claude/WorktreeCreate.json"),
    ),
    (
        "WorktreeRemove",
        include_str!("../fixtures/claude/WorktreeRemove.json"),
    ),
    // Not recorded: written after the schema and the caller in the 2.1.332 binary, as `claude -p`
    // fires neither (the auto mode's classifier refuses; `TeamCreate` is not offered).
    (
        "PermissionDenied",
        include_str!("../fixtures/claude/PermissionDenied.json"),
    ),
    (
        "TeammateIdle",
        include_str!("../fixtures/claude/TeammateIdle.json"),
    ),
];

/// Fields the session adds around the event's own, which the replay does not feed.
const SESSION_FIELDS: &[&str] = &[
    "session_id",
    "transcript_path",
    "cwd",
    "hook_event_name",
    "prompt_id",
    "permission_mode",
    "effort",
    "tool_name",
    "tool_input",
];

#[tokio::test]
async fn the_inputs_recorded_from_claude_code_come_back_whole_on_stdin() {
    for (name, text) in RECORDED {
        let recorded: Value = serde_json::from_str(text).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("input.json");
        let settings = json!({"hooks": {*name: [{"hooks": [{"type": "command",
            "command": format!("cat > {}", out.display())}]}]}});
        let hooks = hooks(dir.path(), &[(Source::Project, settings)]);
        let mut fire = Fire::new(HookEvent::parse(name).unwrap(), "s1");
        if let Some(tool) = recorded["tool_name"].as_str() {
            fire = fire.tool_call(tool, &recorded["tool_input"]);
        }
        for (key, value) in recorded.as_object().unwrap() {
            if !SESSION_FIELDS.contains(&key.as_str()) {
                fire = fire.field(key, value.clone());
            }
        }
        assert_eq!(hooks.fire(fire).await.ran(), 1, "{name}");
        let input: Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        for (key, value) in recorded.as_object().unwrap() {
            if matches!(
                key.as_str(),
                "prompt_id"
                    | "effort"
                    | "transcript_path"
                    | "cwd"
                    | "permission_mode"
                    | "agent_transcript_path"
                    | "background_tasks"
                    | "session_crons"
            ) {
                continue;
            }
            assert_eq!(input.get(key), Some(value), "{name}.{key}");
        }
        for key in input.as_object().unwrap().keys() {
            assert!(
                recorded.get(key).is_some() || key == "prompt_id" || key == "effort",
                "{name}: tmrw writes `{key}`, which claude does not"
            );
        }
    }
}
