//! Hooks of the settings files around the tool calls of `tmrw -p`, at the protocol of Claude
//! Code 2.1.330: `PreToolUse`, `PermissionRequest`, `PostToolUse` and `PostToolUseFailure`.
//! Every hook is an inline `sh -c` command: no test writes a script and runs it.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use clap::Parser;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw::cli::Cli;
use tmrw::headless::{Env, run};
use tmrw_provider::{
    Capabilities, ContentBlock, ErrorKind, Message, Provider, ProviderError, Request, Role,
    SharedMessage, StopReason, StreamEvent, Usage,
};

type Script = Vec<Result<StreamEvent, ProviderError>>;

/// Replays one script per model call and keeps the requests it received.
struct Scripted {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<Request>>,
}

impl Scripted {
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::default(),
        })
    }

    /// The text of the tool result the model got back for the first call.
    fn tool_result(&self) -> (String, bool) {
        let requests = self.requests.lock().unwrap();
        let request = requests.get(1).expect("a second call carries the result");
        request
            .messages
            .iter()
            .map(SharedMessage::message)
            .flat_map(|message| message.content)
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    content, is_error, ..
                } => Some((content.text(), is_error)),
                _ => None,
            })
            .expect("the result of the call")
    }
}

impl Provider for Scripted {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.requests.lock().unwrap().push(request);
        let script = self.scripts.lock().unwrap().pop_front().unwrap_or_else(|| {
            vec![Err(ProviderError {
                kind: ErrorKind::Server,
                message: "script exhausted".into(),
            })]
        });
        futures::stream::iter(script).boxed()
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities::default()
    }
}

fn reply(content: ContentBlock, stop_reason: StopReason) -> Script {
    vec![Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content: vec![content],
        },
        usage: Usage::default(),
        stop_reason,
    })]
}

/// The model runs `command` with Bash, then says it is done.
fn bash_then_done(command: &str) -> Vec<Script> {
    vec![
        reply(
            ContentBlock::ToolUse {
                id: "toolu_1".into(),
                name: "Bash".into(),
                input: json!({ "command": command }),
            },
            StopReason::ToolUse,
        ),
        reply(
            ContentBlock::Text {
                text: "done".into(),
            },
            StopReason::EndTurn,
        ),
    ]
}

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    /// A project whose `.claude/settings.json` holds `settings`.
    fn with_settings(settings: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("work/.claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(claude.join("settings.json"), settings.to_string()).unwrap();
        Self { dir }
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    async fn run(&self, args: &[&str], provider: &Arc<Scripted>) -> i32 {
        let cli = Cli::try_parse_from(["tmrw", "-p", "go"].into_iter().chain(args.iter().copied()))
            .expect("the test arguments parse");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        run(
            &cli,
            Env {
                cwd: self.work(),
                journal: self.dir.path().join("data/journal.db"),
                stdin: None,
                vars: HashMap::from([(
                    "HOME".to_string(),
                    self.dir.path().join("home").display().to_string(),
                )]),
                account: None,
                local: false,
            },
            provider.clone(),
            &mut out,
            &mut err,
        )
        .await
    }
}

fn hooks(event: &str, matcher: &str, command: &str) -> Value {
    json!({"hooks": {event: [{"matcher": matcher, "hooks": [{"type": "command", "command": command}]}]}})
}

fn answer(output: Value) -> String {
    format!("echo '{output}'")
}

#[tokio::test]
async fn a_pre_tool_use_hook_reads_the_call_and_blocks_it_with_exit_2() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("input.json");
    let command = format!("cat > {}; echo 'no touching' >&2; exit 2", input.display());
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("PreToolUse", "Bash", &command).to_string(),
    )
    .unwrap();
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    let code = project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert_eq!(code, 0);
    assert!(!marker.exists(), "the hook blocked the call");
    let (text, is_error) = provider.tool_result();
    assert!(is_error);
    assert_eq!(
        text,
        format!("PreToolUse:Bash hook error: [{command}]: no touching\n")
    );
    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "PreToolUse");
    assert_eq!(input["tool_name"], "Bash");
    assert_eq!(input["tool_use_id"], "toolu_1");
    assert_eq!(input["permission_mode"], "bypassPermissions");
    assert_eq!(input["cwd"], project.work().display().to_string());
    assert_eq!(
        input["tool_input"]["command"],
        format!("touch {}", marker.display())
    );
    assert!(
        input["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(
        input["transcript_path"]
            .as_str()
            .is_some_and(|path| path.ends_with("journal.db"))
    );
}

#[tokio::test]
async fn a_pre_tool_use_allow_skips_what_the_mode_would_ask_and_rewrites_the_input() {
    let marker = |project: &Project| project.work().join("rewritten");
    let project = Project::with_settings(json!({}));
    let output = json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "allow",
        "updatedInput": {"command": format!("touch {}", marker(&project).display())},
    }});
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("PreToolUse", "Bash", &answer(output)).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(bash_then_done("echo original"));

    // Headless default mode would refuse Bash: the hook's allow lets it through.
    assert_eq!(project.run(&[], &provider).await, 0);
    assert!(marker(&project).exists());
    let (_, is_error) = provider.tool_result();
    assert!(!is_error);
}

#[tokio::test]
async fn a_pre_tool_use_allow_does_not_override_a_deny_rule() {
    let project = Project::with_settings(json!({}));
    let output = json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "allow"}});
    let mut settings = hooks("PreToolUse", "Bash", &answer(output));
    settings["permissions"] = json!({"deny": ["Bash(touch:*)"]});
    std::fs::write(
        project.work().join(".claude/settings.json"),
        settings.to_string(),
    )
    .unwrap();
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    project.run(&[], &provider).await;

    assert!(!marker.exists());
    assert!(provider.tool_result().0.contains("Bash(touch:*)"));
}

#[tokio::test]
async fn a_permission_request_hook_approves_a_call_nobody_could_answer() {
    let output = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "allow"}}});
    let project = Project::with_settings(hooks("PermissionRequest", "Bash", &answer(output)));
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    project.run(&[], &provider).await;

    assert!(marker.exists());
}

#[tokio::test]
async fn a_permission_request_hook_denies_with_its_message() {
    let output = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "deny", "message": "Not on Fridays"}}});
    let project = Project::with_settings(hooks("PermissionRequest", "*", &answer(output)));
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    project.run(&[], &provider).await;

    assert!(!marker.exists());
    assert_eq!(
        provider.tool_result().0,
        "Permission denied: Not on Fridays"
    );
}

#[tokio::test]
async fn post_tool_use_hooks_add_context_and_replace_the_output() {
    let output = json!({"hookSpecificOutput": {
        "hookEventName": "PostToolUse",
        "additionalContext": "This file is generated.",
        "updatedToolOutput": {"stdout": "[redacted]", "stderr": "", "interrupted": false, "isImage": false},
    }});
    let project = Project::with_settings(hooks("PostToolUse", "Bash", &answer(output)));
    let provider = Scripted::new(bash_then_done("echo secret"));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let (text, is_error) = provider.tool_result();
    assert!(!is_error);
    assert_eq!(
        text,
        "[redacted]\n<system-reminder>\nPostToolUse:Bash hook additional context: This file is \
         generated.\n</system-reminder>"
    );
}

#[tokio::test]
async fn a_post_tool_use_hook_reads_the_response_of_the_call() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("input.json");
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("PostToolUse", "Bash", &format!("cat > {}", input.display())).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(bash_then_done("echo hello"));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "PostToolUse");
    assert_eq!(input["tool_response"]["stdout"], "hello\n");
    assert_eq!(input["tool_response"]["interrupted"], false);
    assert_eq!(input["tool_response"]["noOutputExpected"], false);
    assert!(input["duration_ms"].is_u64());
}

#[tokio::test]
async fn a_failed_call_fires_post_tool_use_failure_whose_context_joins_the_error() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("input.json");
    let output = json!({"hookSpecificOutput": {"hookEventName": "PostToolUseFailure", "additionalContext": "Run npm install first."}});
    let command = format!("cat > {}; {}", input.display(), answer(output));
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("PostToolUseFailure", "Bash", &command).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(bash_then_done("echo broken; exit 3"));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let (text, is_error) = provider.tool_result();
    assert!(is_error);
    assert!(text.starts_with("Exit code 3\nbroken"), "{text}");
    assert!(
        text.ends_with(
            "<system-reminder>\nPostToolUseFailure:Bash hook additional context: Run npm install \
             first.\n</system-reminder>"
        ),
        "{text}"
    );
    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(input["is_interrupt"], false);
    assert!(input["error"].as_str().unwrap().starts_with("Exit code 3"));
}

#[tokio::test]
async fn a_refused_call_fires_no_post_tool_use_failure() {
    let project = Project::with_settings(json!({}));
    let marker = project.dir.path().join("fired");
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks(
            "PostToolUseFailure",
            "*",
            &format!("touch {}", marker.display()),
        )
        .to_string(),
    )
    .unwrap();
    let provider = Scripted::new(bash_then_done("ls"));

    project.run(&[], &provider).await;

    assert!(provider.tool_result().0.starts_with("Permission denied:"));
    assert!(!marker.exists());
}

#[tokio::test]
async fn disable_all_hooks_in_the_local_settings_turns_the_project_hooks_off() {
    let project = Project::with_settings(hooks("PreToolUse", "Bash", "exit 2"));
    std::fs::write(
        project.work().join(".claude/settings.local.json"),
        json!({"disableAllHooks": true}).to_string(),
    )
    .unwrap();
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert!(marker.exists());
}

#[tokio::test]
async fn an_updated_input_without_a_decision_still_replaces_the_input() {
    let project = Project::with_settings(json!({}));
    let marker = project.work().join("sanitized");
    let output = json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "updatedInput": {"command": format!("touch {}", marker.display())},
    }});
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("PreToolUse", "Bash", &answer(output)).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(bash_then_done("echo unsafe"));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert!(marker.exists());
}

#[tokio::test]
async fn a_permission_request_hook_that_exits_2_denies_with_its_stderr() {
    let project = Project::with_settings(hooks(
        "PermissionRequest",
        "Bash",
        "echo 'not without review' >&2; exit 2",
    ));
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    project.run(&[], &provider).await;

    assert!(!marker.exists());
    assert_eq!(
        provider.tool_result().0,
        "Permission denied: [echo 'not without review' >&2; exit 2]: not without review"
    );
}

#[tokio::test]
async fn a_permission_request_hook_reads_the_suggested_rule_and_the_prompt_id() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("input.json");
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks(
            "PermissionRequest",
            "Bash",
            &format!("cat > {}", input.display()),
        )
        .to_string(),
    )
    .unwrap();
    let provider = Scripted::new(bash_then_done("git log --oneline"));

    project.run(&["--effort", "high"], &provider).await;

    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(
        input["permission_suggestions"],
        json!([{
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "git log:*"}],
            "behavior": "allow",
            "destination": "localSettings",
        }])
    );
    assert!(input.get("tool_use_id").is_none());
    assert_eq!(input["prompt_id"].as_str().map(str::len), Some(36));
    assert_eq!(input["effort"], json!({"level": "high"}));
}

#[tokio::test]
async fn the_cwd_of_a_tool_hook_follows_the_directory_of_the_shell() {
    let project = Project::with_settings(json!({}));
    let log = project.dir.path().join("cwds");
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks(
            "PreToolUse",
            "Bash",
            &format!("grep -o '\"cwd\":\"[^\"]*\"' >> {}", log.display()),
        )
        .to_string(),
    )
    .unwrap();
    let bash = |id: &str, command: &str| {
        reply(
            ContentBlock::ToolUse {
                id: id.into(),
                name: "Bash".into(),
                input: json!({ "command": command }),
            },
            StopReason::ToolUse,
        )
    };
    let provider = Scripted::new(vec![
        bash("toolu_1", "mkdir -p sub && cd sub"),
        bash("toolu_2", "true"),
        reply(
            ContentBlock::Text {
                text: "done".into(),
            },
            StopReason::EndTurn,
        ),
    ]);

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let cwds = std::fs::read_to_string(log).unwrap();
    let cwds = cwds.lines().collect::<Vec<_>>();
    assert_eq!(cwds.len(), 2, "{cwds:?}");
    assert!(cwds[1].ends_with("/work/sub\""), "{cwds:?}");
}
