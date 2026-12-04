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
use tmrw::headless::{Env, run_cli as run};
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
        reply(ContentBlock::text("done"), StopReason::EndTurn),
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
        self.run_output(args, provider).await.0
    }

    /// The exit code and the lines of stdout.
    async fn run_output(&self, args: &[&str], provider: &Arc<Scripted>) -> (i32, String) {
        self.prompt_output("go", args, provider).await
    }

    /// [`Self::run_output`] with `prompt` in place of `go`.
    async fn prompt_output(
        &self,
        prompt: &str,
        args: &[&str],
        provider: &Arc<Scripted>,
    ) -> (i32, String) {
        let cli = Cli::try_parse_from(
            ["tmrw", "-p", prompt]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .expect("the test arguments parse");
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            cli,
            Env {
                cwd: self.work(),
                journal: self.dir.path().join("data/journal.db"),
                stdin: None,
                vars: HashMap::from([
                    (
                        "HOME".to_string(),
                        self.dir.path().join("home").display().to_string(),
                    ),
                    // The task hooks are tried in `-p`, which offers the task tools only so.
                    ("CLAUDE_CODE_ENABLE_TASKS".to_string(), "true".to_string()),
                ]),
                account: None,
                local: false,
                trust: Default::default(),
                host: None,
                sdk_mcp: None,
            },
            provider.clone(),
            &mut out,
            &mut err,
        )
        .await;
        (code, String::from_utf8(out).unwrap())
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
            .is_some_and(|path| path.ends_with(".jsonl"))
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
async fn a_deny_rule_wins_over_a_permission_request_hook_that_allows() {
    let output = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "allow"}}});
    let mut settings = hooks("PermissionRequest", "*", &answer(output));
    settings["permissions"] = json!({ "deny": ["Bash(touch:*)"] });
    let project = Project::with_settings(settings);
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    project.run(&[], &provider).await;

    assert!(!marker.exists());
    let (text, is_error) = provider.tool_result();
    assert!(is_error, "{text}");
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
async fn with_the_edit_diff_on_a_post_tool_use_hook_reads_the_files_the_command_changed() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("input.json");
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("PostToolUse", "Bash", &format!("cat > {}", input.display())).to_string(),
    )
    .unwrap();
    // Only the user's settings turn it on.
    let user = project.dir.path().join("home/.claude");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::write(
        user.join("settings.json"),
        json!({"bashEditDiffEnabled": true}).to_string(),
    )
    .unwrap();
    std::fs::write(project.work().join("notes.txt"), "one\n").unwrap();
    let provider = Scripted::new(bash_then_done("echo two >> notes.txt"));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    let diff = &input["tool_response"]["bashEditDiff"];
    let path = project.work().join("notes.txt").display().to_string();
    assert_eq!(diff["changedFiles"], json!([path]));
    assert_eq!(diff["moreFiles"], 0);
    assert_eq!(diff["files"][0]["filePath"], path);
    assert_eq!(
        diff["files"][0]["hunks"][0]["lines"],
        json!([" one", "+two"])
    );
    assert!(
        !provider.tool_result().0.contains("notes.txt"),
        "the model does not get the diff"
    );
}

#[tokio::test]
async fn without_the_setting_bash_reports_no_diff() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("input.json");
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("PostToolUse", "Bash", &format!("cat > {}", input.display())).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(bash_then_done("echo two > notes.txt"));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert!(input["tool_response"].get("bashEditDiff").is_none());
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
    let provider = Scripted::new(bash_then_done("touch made"));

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
    let provider = Scripted::new(bash_then_done("git fetch --all"));

    project.run(&["--effort", "high"], &provider).await;

    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(
        input["permission_suggestions"],
        json!([{
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "git fetch:*"}],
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
        reply(ContentBlock::text("done"), StopReason::EndTurn),
    ]);

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let cwds = std::fs::read_to_string(log).unwrap();
    let cwds = cwds.lines().collect::<Vec<_>>();
    assert_eq!(cwds.len(), 2, "{cwds:?}");
    assert!(cwds[1].ends_with("/work/sub\""), "{cwds:?}");
}

// --- The events of the loop: SessionStart, UserPromptSubmit, PostToolBatch, Stop, StopFailure ---

impl Scripted {
    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The text of every block of call `n`'s messages, in order.
    fn texts(&self, n: usize) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests[n]
            .messages
            .iter()
            .map(SharedMessage::message)
            .flat_map(|message| message.content)
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text),
                ContentBlock::ToolResult { content, .. } => Some(content.text()),
                _ => None,
            })
            .collect()
    }
}

fn done() -> Vec<Script> {
    vec![reply(ContentBlock::text("done"), StopReason::EndTurn)]
}

#[tokio::test]
async fn a_user_prompt_submit_hook_that_exits_2_refuses_the_prompt_before_any_model_call() {
    let project = Project::with_settings(hooks(
        "UserPromptSubmit",
        "",
        "echo 'no secrets' >&2; exit 2",
    ));
    let provider = Scripted::new(done());

    let (code, out) = project
        .run_output(&["--output-format", "stream-json", "--verbose"], &provider)
        .await;

    // As `claude -p`: a success whose result is the block, after an informational line.
    assert_eq!(provider.calls(), 0);
    assert_eq!(code, 0);
    let lines = out
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let message = "UserPromptSubmit operation blocked by hook:\n[echo 'no secrets' >&2; exit 2]: \
                   no secrets\n\n\nOriginal prompt: go";
    let informational = lines
        .iter()
        .find(|line| line["subtype"] == "informational")
        .unwrap();
    assert_eq!(informational["content"], message);
    assert_eq!(informational["level"], "warning");
    assert_eq!(informational["prevent_continuation"], true);
    assert_eq!(
        informational["prompt_submit_outcome"]["kind"],
        "blocked_by_hook"
    );
    let result = lines.last().unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["num_turns"], 0);
    assert_eq!(result["result"], message);
}

#[tokio::test]
async fn session_start_and_user_prompt_submit_context_go_with_the_first_prompt() {
    let output = json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": "Ticket #42."}});
    let mut settings = hooks("UserPromptSubmit", "", &answer(output));
    settings["hooks"]["SessionStart"] =
        json!([{"matcher": "startup", "hooks": [{"command": "echo 'Branch: main'"}]}]);
    let project = Project::with_settings(settings);
    let provider = Scripted::new(done());

    project.run(&[], &provider).await;

    // The names of the deferred tools, told after the prompt too, are not the hooks' business.
    let texts = provider
        .texts(0)
        .into_iter()
        .filter(|text| !text.contains("deferred tools are now available"))
        .collect::<Vec<_>>();
    let prompt = texts.iter().position(|text| text == "go").unwrap();
    assert_eq!(
        texts[prompt + 1..],
        [
            "<system-reminder>\nSessionStart:startup hook success: Branch: main\n</system-reminder>",
            "<system-reminder>\nUserPromptSubmit hook additional context: Ticket #42.\n</system-reminder>",
        ]
    );
}

#[tokio::test]
async fn a_stop_hook_sends_the_model_back_once_then_lets_it_stop() {
    let project = Project::with_settings(json!({}));
    let seen = project.dir.path().join("seen");
    let input = project.dir.path().join("stop.json");
    let command = format!(
        "cat > {input}; if [ -e {seen} ]; then exit 0; fi; touch {seen}; echo 'Run the tests first' >&2; exit 2",
        input = input.display(),
        seen = seen.display()
    );
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("Stop", "", &command).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(vec![done().remove(0), done().remove(0)]);

    assert_eq!(project.run(&[], &provider).await, 0);

    assert_eq!(provider.calls(), 2);
    let last = provider.texts(1).pop().unwrap();
    assert_eq!(
        last,
        format!(
            "<system-reminder>\nStop hook feedback:\n[{command}]: Run the tests first\n\n\
             </system-reminder>"
        )
    );
    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(input["stop_hook_active"], true);
    assert_eq!(input["last_assistant_message"], "done");
    assert_eq!(input["prompt_id"].as_str().map(str::len), Some(36));
    assert_eq!(input["background_tasks"], json!([]));
}

#[tokio::test]
async fn a_post_tool_batch_hook_adds_context_and_can_stop_the_loop() {
    let output = json!({"decision": "block", "reason": "Enough", "hookSpecificOutput": {"hookEventName": "PostToolBatch", "additionalContext": "Two files read."}});
    let project = Project::with_settings(hooks("PostToolBatch", "", &answer(output)));
    let provider = Scripted::new(bash_then_done("echo hi"));

    assert_eq!(
        project
            .run(&["--permission-mode", "bypassPermissions"], &provider)
            .await,
        0
    );

    // The loop stopped before the second call.
    assert_eq!(provider.calls(), 1);
}

#[tokio::test]
async fn stop_failure_hooks_hear_of_an_api_error() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("failure.json");
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks(
            "StopFailure",
            "rate_limit",
            &format!("cat > {}", input.display()),
        )
        .to_string(),
    )
    .unwrap();
    let provider = Scripted::new(vec![vec![Err(ProviderError {
        kind: ErrorKind::RateLimited,
        message: "429 Too Many Requests".into(),
    })]]);

    project.run(&[], &provider).await;

    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "StopFailure");
    assert_eq!(input["error"], "rate_limit");
    assert_eq!(input["error_details"], "429 Too Many Requests");
}

// --- Model hooks: the provider of the session judges ------------------------------------------

impl Scripted {
    /// The system prompt and tool names of call `n`.
    fn shape(&self, n: usize) -> (String, Vec<String>) {
        let requests = self.requests.lock().unwrap();
        let request = &requests[n];
        let tools = request.tools.iter().map(|tool| tool.name.clone()).collect();
        (request.system.to_string(), tools)
    }
}

fn says(text: &str) -> Script {
    reply(ContentBlock::text(text), StopReason::EndTurn)
}

#[tokio::test]
async fn a_prompt_hook_is_judged_by_the_session_provider_and_its_no_blocks_the_call() {
    let settings = json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
        {"type": "prompt", "prompt": "Refuse any rm. $ARGUMENTS", "continueOnBlock": true}
    ]}]}});
    let project = Project::with_settings(settings);
    let marker = project.work().join("created");
    let mut scripts = bash_then_done(&format!("touch {}", marker.display()));
    scripts.insert(
        1,
        says("{\"ok\": false, \"reason\": \"touch is not allowed today\"}"),
    );
    let provider = Scripted::new(scripts);

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert!(!marker.exists());
    let (system, tools) = provider.shape(1);
    assert!(
        system.contains("\"ok\" decides what happens next"),
        "{system}"
    );
    assert!(tools.is_empty());
    let texts = provider.texts(1);
    assert!(texts[0].starts_with("Refuse any rm. {"), "{texts:?}");
    let result = provider
        .texts(2)
        .into_iter()
        .find(|text| text.contains("hook error"))
        .unwrap();
    assert_eq!(
        result,
        "PreToolUse:Bash hook error: [Refuse any rm. $ARGUMENTS]: touch is not allowed today"
    );
}

#[tokio::test]
async fn an_agent_hook_runs_as_a_subagent_that_may_only_read() {
    let settings = json!({"hooks": {"Stop": [{"hooks": [
        {"type": "agent", "prompt": "The README mentions the new flag."}
    ]}]}});
    let project = Project::with_settings(settings);
    let provider = Scripted::new(vec![says("done"), says("{\"ok\": true}")]);

    assert_eq!(project.run(&[], &provider).await, 0);

    assert_eq!(provider.calls(), 2);
    let (system, mut tools) = provider.shape(1);
    assert!(system.contains("Read, Grep and Glob"), "{system}");
    tools.sort();
    assert_eq!(tools, ["Glob", "Grep", "Read"]);
}

#[tokio::test]
async fn the_subagent_of_an_agent_hook_fires_no_hook_itself() {
    let settings = json!({"hooks": {"PreToolUse": [{"matcher": "Read", "hooks": [
        {"type": "agent", "prompt": "The file is not a secret."}
    ]}]}});
    let project = Project::with_settings(settings);
    std::fs::write(project.work().join("notes.txt"), "hello").unwrap();
    let read = |id: &str| {
        reply(
            ContentBlock::ToolUse {
                id: id.into(),
                name: "Read".into(),
                input: json!({ "file_path": "notes.txt" }),
            },
            StopReason::ToolUse,
        )
    };
    // The model reads; the hook's subagent reads too, then answers; the model is done. A hook
    // fired by the subagent's own Read would ask for one more call.
    let provider = Scripted::new(vec![
        read("toolu_1"),
        read("toolu_2"),
        says("{\"ok\": true}"),
        says("done"),
    ]);

    assert_eq!(project.run(&[], &provider).await, 0);

    assert_eq!(provider.calls(), 4);
    assert!(
        !provider
            .texts(3)
            .iter()
            .any(|text| text.contains("hook error"))
    );
}

#[tokio::test]
async fn a_prompt_hook_names_a_model_by_its_alias_and_falls_back_on_the_session_model() {
    let settings = json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
        {"type": "prompt", "prompt": "Refuse everything.", "model": "haiku"}
    ]}]}});
    let project = Project::with_settings(settings);
    let marker = project.work().join("created");
    let mut scripts = bash_then_done(&format!("touch {}", marker.display()));
    // The provider refuses the hook's model, then the session's model judges.
    scripts.insert(
        1,
        vec![Err(ProviderError {
            kind: ErrorKind::InvalidRequest,
            message: "model not available".into(),
        })],
    );
    scripts.insert(2, says("{\"ok\": false, \"reason\": \"no\"}"));
    let provider = Scripted::new(scripts);

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert!(!marker.exists());
    let requests = provider.requests.lock().unwrap();
    let alias = tmrw_provider::ClaudeModel::alias("haiku").unwrap();
    assert_eq!(requests[1].model, alias);
    assert_eq!(requests[2].model, requests[0].model);
}

// --- Background hooks ---------------------------------------------------------------------------

#[tokio::test]
async fn an_async_hook_does_not_hold_the_call_and_its_context_reaches_a_later_call() {
    let output = json!({"hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": "Tests passed after the edit."}});
    let settings = json!({"hooks": {"PostToolUse": [{"matcher": "Bash", "hooks": [
        {"command": answer(output), "async": true}
    ]}]}});
    let project = Project::with_settings(settings);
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
        bash("toolu_1", "true"),
        bash("toolu_2", "sleep 1"),
        says("done"),
    ]);

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert_eq!(provider.calls(), 3);
    assert!(
        provider
            .texts(2)
            .iter()
            .any(|text| text.contains("Tests passed after the edit.")),
        "{:?}",
        provider.texts(2)
    );
    // The results themselves carry nothing of an async hook.
    let (first, _) = provider.tool_result();
    assert!(!first.contains("Tests passed"), "{first}");
}

#[tokio::test]
async fn session_end_hooks_run_when_the_run_ends() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("end.json");
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("SessionEnd", "", &format!("cat > {}", input.display())).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(done());

    project.run(&[], &provider).await;

    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "SessionEnd");
    assert_eq!(input["reason"], "other");
}

// --- Plugins ------------------------------------------------------------------------------------

/// Installs the plugin `name@market` for the user, with `hooks` as its `hooks/hooks.json`, and
/// enables it (or not) in the user's settings.
fn install_plugin(project: &Project, name: &str, hooks: &Value, enabled: bool) -> PathBuf {
    let claude = project.dir.path().join("home/.claude");
    let root = claude.join(format!("plugins/cache/market/{name}/1.0.0"));
    std::fs::create_dir_all(root.join("hooks")).unwrap();
    std::fs::write(root.join("hooks/hooks.json"), hooks.to_string()).unwrap();
    let installed = json!({"version": 2, "plugins": {format!("{name}@market"): [
        {"scope": "user", "installPath": root, "version": "1.0.0"}
    ]}});
    std::fs::write(
        claude.join("plugins/installed_plugins.json"),
        installed.to_string(),
    )
    .unwrap();
    std::fs::write(
        claude.join("plugins/known_marketplaces.json"),
        json!({"market": {"source": {"source": "github", "repo": "a/b"}}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        claude.join("settings.json"),
        json!({"enabledPlugins": {format!("{name}@market"): enabled}}).to_string(),
    )
    .unwrap();
    root
}

#[tokio::test]
async fn the_hooks_of_an_enabled_plugin_run_with_its_root_and_data() {
    let project = Project::with_settings(json!({}));
    let log = project.dir.path().join("plugin.log");
    let hooks = json!({"description": "guard", "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
        {"type": "command", "command": format!("echo \"$CLAUDE_PLUGIN_ROOT|$CLAUDE_PLUGIN_DATA\" > {}", log.display())},
        {"type": "command", "command": "printf '%s' \"${CLAUDE_PLUGIN_ROOT}\" > /dev/null; echo 'plugin says no' >&2; exit 2"},
    ]}]}});
    let root = install_plugin(&project, "guard", &hooks, true);
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert!(!marker.exists(), "the plugin's hook blocked the call");
    let logged = std::fs::read_to_string(log).unwrap();
    let data = project
        .dir
        .path()
        .join("home/.claude/plugins/data/guard-market");
    assert_eq!(
        logged.trim(),
        format!("{}|{}", root.display(), data.display())
    );
}

#[tokio::test]
async fn a_disabled_plugin_runs_no_hook() {
    let project = Project::with_settings(json!({}));
    let hooks = json!({"hooks": {"PreToolUse": [{"hooks": [{"command": "exit 2"}]}]}});
    install_plugin(&project, "off", &hooks, false);
    let marker = project.work().join("created");
    let provider = Scripted::new(bash_then_done(&format!("touch {}", marker.display())));

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert!(marker.exists());
}

// --- Hook lifecycle in stream-json ---------------------------------------------------------------

fn lines_of(out: &str) -> Vec<Value> {
    out.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn include_hook_events_prints_each_run_started_and_its_response() {
    let mut settings = hooks("PreToolUse", "Bash", "echo checked; exit 0");
    settings["hooks"]["SessionStart"] = json!([{"hooks": [{"command": "echo ready"}]}]);
    let project = Project::with_settings(settings);
    let provider = Scripted::new(bash_then_done("true"));

    let (_, out) = project
        .run_output(
            &[
                "--permission-mode",
                "bypassPermissions",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-hook-events",
            ],
            &provider,
        )
        .await;

    let lines = lines_of(&out);
    let hooks = lines
        .iter()
        .filter(|line| {
            matches!(
                line["subtype"].as_str(),
                Some("hook_started" | "hook_response")
            )
        })
        .collect::<Vec<_>>();
    let events = hooks
        .iter()
        .map(|line| format!("{} {}", line["subtype"], line["hook_name"]))
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        [
            "\"hook_started\" \"SessionStart:startup\"",
            "\"hook_response\" \"SessionStart:startup\"",
            "\"hook_started\" \"PreToolUse:Bash\"",
            "\"hook_response\" \"PreToolUse:Bash\"",
        ]
    );
    let response = hooks[3];
    assert_eq!(response["hook_event"], "PreToolUse");
    assert_eq!(response["stdout"], "checked\n");
    assert_eq!(response["exit_code"], 0);
    assert_eq!(response["outcome"], "success");
    assert_eq!(response["hook_id"], hooks[2]["hook_id"]);
}

#[tokio::test]
async fn without_the_flag_stream_json_prints_only_the_session_start_runs() {
    let mut settings = hooks("PreToolUse", "Bash", "exit 0");
    settings["hooks"]["SessionStart"] = json!([{"hooks": [{"command": "echo ready"}]}]);
    let project = Project::with_settings(settings);
    let provider = Scripted::new(bash_then_done("true"));

    let (_, out) = project
        .run_output(
            &[
                "--permission-mode",
                "bypassPermissions",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            &provider,
        )
        .await;

    let names = lines_of(&out)
        .iter()
        .filter(|line| line["subtype"] == "hook_started")
        .map(|line| line["hook_event"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(names, ["SessionStart"]);
}

fn call(id: &str, name: &str, input: Value) -> Script {
    reply(
        ContentBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
        },
        StopReason::ToolUse,
    )
}

fn lines_in(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_skill_s_hooks_run_once_it_is_invoked_and_a_once_hook_runs_once() {
    let project = Project::with_settings(json!({}));
    let log = project.dir.path().join("log");
    let skill = project.work().join(".claude/skills/guard");
    std::fs::create_dir_all(&skill).unwrap();
    let text = r#"---
name: guard
description: Guards the shell
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: "echo every >> LOG"
        - type: command
          command: "echo once >> LOG"
          once: true
---
Guard the shell.
"#;
    let text = text.replace("LOG", &log.display().to_string());
    std::fs::write(skill.join("SKILL.md"), text).unwrap();
    let bash = |id: &str| call(id, "Bash", json!({ "command": "true" }));
    let provider = Scripted::new(vec![
        bash("toolu_1"),
        call("toolu_2", "Skill", json!({ "skill": "guard" })),
        bash("toolu_3"),
        bash("toolu_4"),
        says("done"),
    ]);

    let code = project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert_eq!(code, 0);
    // The hooks of one event run at once, as in Claude Code: their order in the log is free.
    let mut lines = lines_in(&log);
    lines.sort();
    assert_eq!(lines, ["every", "every", "once"]);
}

#[tokio::test]
async fn an_agent_s_hooks_run_on_its_own_calls_and_its_stop_hook_when_it_finishes() {
    let project = Project::with_settings(json!({}));
    let log = project.dir.path().join("log");
    let agents = project.work().join(".claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    let text = r#"---
name: checker
description: Checks
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: "echo agent >> LOG"
  Stop:
    - hooks:
        - type: command
          command: "echo stop >> LOG"
---
Check things.
"#;
    let text = text.replace("LOG", &log.display().to_string());
    std::fs::write(agents.join("checker.md"), text).unwrap();
    let bash = |id: &str| call(id, "Bash", json!({ "command": "true" }));
    let task = json!({
        "subagent_type": "checker",
        "description": "check",
        "prompt": "Check.",
        "run_in_background": false,
    });
    let provider = Scripted::new(vec![
        call("toolu_1", "Task", task),
        bash("toolu_2"),
        says("checked"),
        bash("toolu_3"),
        says("done"),
    ]);

    let code = project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert_eq!(code, 0);
    assert_eq!(lines_in(&log), ["agent", "stop"]);
}

// --- TaskCreated, TaskCompleted, CwdChanged ---

#[tokio::test]
async fn a_task_created_hook_that_exits_2_deletes_the_task_and_fails_the_call() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("input.json");
    let command = format!(
        "cat > {}; echo 'Subjects start with a ticket' >&2; exit 2",
        input.display()
    );
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("TaskCreated", "", &command).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(vec![
        call(
            "toolu_1",
            "TaskCreate",
            json!({"subject": "Add login", "description": "Login and signup endpoints"}),
        ),
        call("toolu_2", "TaskList", json!({})),
        says("done"),
    ]);

    let code = project.run(&[], &provider).await;

    assert_eq!(code, 0);
    let (text, is_error) = provider.tool_result();
    assert!(is_error);
    assert_eq!(
        text,
        format!("TaskCreated hook feedback:\n[{command}]: Subjects start with a ticket\n")
    );
    assert_eq!(provider.texts(2).last().unwrap(), "No tasks found");
    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "TaskCreated");
    assert_eq!(input["task_id"], "1");
    assert_eq!(input["task_subject"], "Add login");
    assert_eq!(input["task_description"], "Login and signup endpoints");
}

#[tokio::test]
async fn a_task_completed_hook_that_blocks_keeps_the_task_open() {
    let project = Project::with_settings(json!({}));
    let log = project.dir.path().join("log");
    let block = json!({"decision": "block", "reason": "Tests are failing"});
    let command = format!(
        "grep -o '\"task_subject\":\"[^\"]*\"' >> {}; echo '{block}'",
        log.display()
    );
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("TaskCompleted", "", &command).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(vec![
        call("toolu_1", "TaskCreate", json!({"subject": "Fix the build"})),
        call(
            "toolu_2",
            "TaskUpdate",
            json!({"taskId": "1", "status": "in_progress"}),
        ),
        call(
            "toolu_3",
            "TaskUpdate",
            json!({"taskId": "1", "status": "completed"}),
        ),
        call("toolu_4", "TaskList", json!({})),
        says("done"),
    ]);

    let code = project.run(&[], &provider).await;

    assert_eq!(code, 0);
    let texts = provider.texts(4);
    let results = &texts[texts.len() - 3..];
    assert_eq!(results[0], "Updated task #1 status");
    assert_eq!(
        results[1],
        format!("TaskCompleted hook feedback:\n[{command}]: Tests are failing")
    );
    assert_eq!(results[2], "#1 [in_progress] Fix the build");
    assert_eq!(lines_in(&log), ["\"task_subject\":\"Fix the build\""]);
}

#[tokio::test]
async fn a_cd_of_the_main_conversation_fires_cwd_changed() {
    let project = Project::with_settings(json!({}));
    let log = project.dir.path().join("log");
    let command = format!("grep -o '\"[a-z_]*cwd\":\"[^\"]*\"' >> {}", log.display());
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("CwdChanged", "", &command).to_string(),
    )
    .unwrap();
    let bash = |id: &str, command: &str| call(id, "Bash", json!({ "command": command }));
    let provider = Scripted::new(vec![
        bash("toolu_1", "mkdir -p sub && cd sub"),
        bash("toolu_2", "true"),
        says("done"),
    ]);

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let work = std::fs::canonicalize(project.work()).unwrap();
    let sub = work.join("sub");
    assert_eq!(
        lines_in(&log),
        [
            format!("\"cwd\":\"{}\"", sub.display()),
            format!("\"new_cwd\":\"{}\"", sub.display()),
            format!("\"old_cwd\":\"{}\"", work.display()),
        ],
        "one change, the second command stays"
    );
}

#[tokio::test]
async fn a_watched_file_that_a_command_changes_fires_file_changed() {
    let project = Project::with_settings(json!({}));
    let input = project.dir.path().join("input.json");
    std::fs::write(project.work().join("data.csv"), "a\r\n").unwrap();
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks(
            "FileChanged",
            "data.csv",
            &format!("cat > {}", input.display()),
        )
        .to_string(),
    )
    .unwrap();
    let bash = |id: &str, command: &str| call(id, "Bash", json!({ "command": command }));
    let provider = Scripted::new(vec![
        bash(
            "toolu_1",
            "sleep 0.7; printf 'a\\r\\nb\\r\\n' > data.csv; sleep 1.5",
        ),
        says("done"),
    ]);

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let input: Value = serde_json::from_str(&std::fs::read_to_string(input).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "FileChanged");
    assert_eq!(input["event"], "change");
    assert_eq!(
        input["file_path"],
        project.work().join("data.csv").display().to_string()
    );
}

// --- UserPromptExpansion, InstructionsLoaded ---

/// A project with the command `/deploy` and `settings`.
fn deploying(settings: Value) -> Project {
    let project = Project::with_settings(settings);
    let commands = project.work().join(".claude/commands");
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(commands.join("deploy.md"), "Deploy to $ARGUMENTS.\n").unwrap();
    project
}

#[tokio::test]
async fn a_user_prompt_expansion_hook_that_exits_2_keeps_the_command_from_the_model() {
    let input = tempfile::NamedTempFile::new().unwrap();
    let command = format!(
        "cat > {}; echo 'No deploys on Friday' >&2; exit 2",
        input.path().display()
    );
    let project = deploying(hooks("UserPromptExpansion", "deploy", &command));
    let provider = Scripted::new(done());

    let (code, out) = project.prompt_output("/deploy prod", &[], &provider).await;

    assert_eq!(code, 0);
    assert_eq!(provider.calls(), 0, "the model is not called");
    assert!(
        out.contains(&format!(
            "UserPromptExpansion operation blocked by hook:\n[{command}]: No deploys on Friday\n\n\
             Original prompt: /deploy prod"
        )),
        "{out}"
    );
    let input: Value =
        serde_json::from_str(&std::fs::read_to_string(input.path()).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "UserPromptExpansion");
    assert_eq!(input["expansion_type"], "slash_command");
    assert_eq!(input["command_name"], "deploy");
    assert_eq!(input["command_args"], "prod");
    assert_eq!(input["command_source"], "projectSettings");
    assert_eq!(input["prompt"], "/deploy prod");
}

#[tokio::test]
async fn user_prompt_expansion_context_follows_the_expanded_prompt() {
    let output = json!({"hookSpecificOutput": {
        "hookEventName": "UserPromptExpansion",
        "additionalContext": "Check the release notes first.",
    }});
    let project = deploying(hooks("UserPromptExpansion", "", &answer(output)));
    let provider = Scripted::new(done());

    project.prompt_output("/deploy prod", &[], &provider).await;

    let texts = provider.texts(0);
    let prompt = texts
        .iter()
        .find(|text| text.contains("Deploy to prod."))
        .unwrap();
    assert!(
        prompt.ends_with(
            "<system-reminder>\nUserPromptExpansion hook additional context: Check the release \
             notes first.\n</system-reminder>"
        ),
        "{prompt}"
    );
}

#[tokio::test]
async fn instructions_loaded_hooks_hear_of_each_file_read_at_the_start() {
    let project = Project::with_settings(json!({}));
    let log = project.dir.path().join("log");
    std::fs::write(project.work().join("CLAUDE.md"), "Be brief.\n@extra.md\n").unwrap();
    std::fs::write(project.work().join("extra.md"), "Use tabs.\n").unwrap();
    let command = format!("cat >> {}; echo >> {}", log.display(), log.display());
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("InstructionsLoaded", "", &command).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(vec![
        call("toolu_1", "Bash", json!({ "command": "sleep 1" })),
        says("done"),
    ]);

    project
        .run(&["--permission-mode", "bypassPermissions"], &provider)
        .await;

    let (claude_md, extra) = (
        project.work().join("CLAUDE.md").display().to_string(),
        project.work().join("extra.md").display().to_string(),
    );
    let inputs = lines_in(&log)
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(inputs.len(), 2, "{inputs:?}");
    assert_eq!(inputs[0]["hook_event_name"], "InstructionsLoaded");
    assert_eq!(inputs[0]["file_path"], claude_md.as_str());
    assert_eq!(inputs[0]["memory_type"], "Project");
    assert_eq!(inputs[0]["load_reason"], "session_start");
    assert_eq!(inputs[1]["file_path"], extra.as_str());
    assert_eq!(inputs[1]["load_reason"], "include");
    assert_eq!(inputs[1]["parent_file_path"], claude_md.as_str());
}

#[tokio::test]
async fn add_dir_adds_a_working_directory_then_fires_directory_added() {
    let project = Project::with_settings(json!({}));
    let seen = project.dir.path().join("seen.json");
    let command = format!(
        "cat > {} && echo '{}'",
        seen.display(),
        json!({"systemMessage": "indexed"})
    );
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks("DirectoryAdded", "slash_command", &command).to_string(),
    )
    .unwrap();
    let other = project.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let provider = Scripted::new(vec![]);

    let (code, out) = project
        .prompt_output("/add-dir ../other", &["--output-format", "json"], &provider)
        .await;

    assert_eq!(code, 0);
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        result["result"],
        format!(
            "Added {} as a working directory for this session\nDirectoryAdded hook: indexed",
            other.display()
        )
    );
    let input: Value = serde_json::from_str(&std::fs::read_to_string(&seen).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "DirectoryAdded");
    assert_eq!(input["directory"], other.display().to_string());
    assert_eq!(input["source"], "slash_command");
    assert_eq!(provider.calls(), 0);

    for (typed, said) in [
        (
            ".",
            ". is already the current working directory.".to_owned(),
        ),
        (
            "sub",
            format!(
                "Path {} was not found.",
                project.work().join("sub").display()
            ),
        ),
        (
            ".claude",
            format!(
                ".claude is already accessible within the current working directory {}.",
                project.work().display()
            ),
        ),
    ] {
        let (_, out) = project
            .prompt_output(
                &format!("/add-dir {typed}"),
                &["--output-format", "json"],
                &provider,
            )
            .await;
        let result: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(result["result"], said);
    }
}

#[tokio::test]
async fn system_init_names_the_directories_of_add_dir() {
    let project = Project::with_settings(json!({}));
    let other = project.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let provider = Scripted::new(vec![reply(ContentBlock::text("done"), StopReason::EndTurn)]);

    let (code, out) = project
        .run_output(
            &[
                "--add-dir",
                "../other",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            &provider,
        )
        .await;

    assert_eq!(code, 0);
    let init: Value = serde_json::from_str(out.lines().next().unwrap()).unwrap();
    assert_eq!(
        init["additional_directories"],
        json!([other.display().to_string()])
    );
}

/// A `PreToolUse` hook defers the second of two calls of one message: the turn ends with the
/// first one answered, and `--resume` calls the hook again and runs the deferred one once the host
/// approved it, then hands the model both results in one message, in the order of the calls.
#[tokio::test]
async fn a_call_deferred_beside_another_call_of_its_message_runs_on_resume_with_both_results() {
    let project = Project::with_settings(json!({}));
    // The host approves between the two runs: the hook, called again on resume, lets it run.
    let approved = project.dir.path().join("approved");
    let defer = json!({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "defer"}});
    std::fs::write(
        project.work().join(".claude/settings.json"),
        hooks(
            "PreToolUse",
            "Bash",
            &format!(
                "if grep -q defer-me && [ ! -e {} ]; then {}; fi",
                approved.display(),
                answer(defer)
            ),
        )
        .to_string(),
    )
    .unwrap();
    let (one, two) = (project.work().join("one"), project.work().join("two"));
    let call = |id: &str, command: String| ContentBlock::ToolUse {
        id: id.into(),
        name: "Bash".into(),
        input: json!({ "command": command }),
    };
    let first = Scripted::new(vec![vec![Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content: vec![
                call("toolu_1", format!("touch {}", one.display())),
                call("toolu_2", format!("touch {} # defer-me", two.display())),
            ],
        },
        usage: Usage::default(),
        stop_reason: StopReason::ToolUse,
    })]]);
    let args = [
        "--permission-mode",
        "bypassPermissions",
        "--output-format",
        "json",
    ];

    let (code, out) = project.run_output(&args, &first).await;

    assert_eq!(code, 0, "{out}");
    let result: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(result["deferred_tool_use"]["id"], "toolu_2", "{result}");
    assert!(one.exists(), "the call beside it ran");
    assert!(!two.exists(), "the deferred call waits");

    let session = result["session_id"].as_str().unwrap().to_owned();
    std::fs::write(&approved, "").unwrap();
    let second = Scripted::new(vec![
        reply(ContentBlock::text("both done"), StopReason::EndTurn),
        reply(ContentBlock::text("ok"), StopReason::EndTurn),
    ]);
    let resumed: Vec<&str> = ["--resume", session.as_str()]
        .into_iter()
        .chain(args)
        .collect();
    let (code, out) = project.prompt_output("next", &resumed, &second).await;

    assert_eq!(code, 0, "{out}");
    assert!(two.exists(), "the deferred call ran on resume");
    let requests = second.requests.lock().unwrap();
    let last = requests[0]
        .messages
        .last()
        .map(SharedMessage::message)
        .expect("the results of the message");
    let answered: Vec<String> = last
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(answered, ["toolu_1", "toolu_2"]);
}
