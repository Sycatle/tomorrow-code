use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use clap::Parser;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw::cli::Cli;
use tmrw::headless::{Env, Stdin, run_cli as run};
use tmrw_provider::{
    CacheMode, Capabilities, ContentBlock, Effort, ErrorKind, ImageSource, Message, Provider,
    ProviderError, Recorded, Request, Role, SharedMessage, StopReason, StreamEvent, Usage,
};

#[path = "../../tmrw-mcp/tests/support/mod.rs"]
mod support;

type Script = Vec<Result<StreamEvent, ProviderError>>;

/// Replays one script per model call and keeps the requests it received.
struct Scripted {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<Request>>,
    capabilities: Capabilities,
}

impl Scripted {
    /// Declares what the Anthropic adapter does: explicit cache breakpoints, deferred tools and
    /// server tools.
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        Self::declaring(
            scripts,
            Capabilities {
                cache: CacheMode::Breakpoints,
                deferred_tools: true,
                server_tools: true,
                effort: true,
                thinking: true,
                ..Capabilities::default()
            },
        )
    }

    /// Declares what the OpenAI adapter does: a keyed cache, no deferred or server tools.
    fn openai(scripts: Vec<Script>) -> Arc<Self> {
        Self::declaring(
            scripts,
            Capabilities {
                cache: CacheMode::Keyed,
                effort: true,
                thinking: true,
                ..Capabilities::default()
            },
        )
    }

    fn declaring(scripts: Vec<Script>, capabilities: Capabilities) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::default(),
            capabilities,
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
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
        self.capabilities
    }
}

fn usage(input: u64, output: u64) -> Usage {
    Usage {
        input_tokens: input,
        output_tokens: output,
        cache_read_input_tokens: 7,
        cache_creation_input_tokens: 3,
        cache_creation_1h_input_tokens: 2,
        web_search_requests: 0,
        ..Usage::default()
    }
}

fn text_reply(text: &str) -> Script {
    vec![
        Ok(StreamEvent::TextDelta {
            text: text.chars().take(2).collect(),
        }),
        Ok(StreamEvent::TextDelta {
            text: text.chars().skip(2).collect(),
        }),
        Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text(text)],
            },
            usage: usage(10, 4),
            stop_reason: StopReason::EndTurn,
        }),
    ]
}

fn tool_reply(id: &str, name: &str, input: Value) -> Script {
    vec![Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
        },
        usage: usage(20, 6),
        stop_reason: StopReason::ToolUse,
    })]
}

fn failure(kind: ErrorKind, message: &str) -> Script {
    vec![Err(ProviderError {
        kind,
        message: message.into(),
    })]
}

struct Outcome {
    code: i32,
    out: String,
    err: String,
}

impl Outcome {
    /// The last `result` line of a `stream-json` run.
    fn result(&self) -> Value {
        self.lines()
            .into_iter()
            .rfind(|line| line["type"] == "result")
            .expect("a result line")
    }

    fn lines(&self) -> Vec<Value> {
        self.out
            .lines()
            .map(|line| serde_json::from_str(line).expect("every stdout line is JSON"))
            .collect()
    }

    /// The lines Claude Code prints too: without the `cache_turn`, `security` and `judge` lines of
    /// tmrw, which a reader ignores as unknown `system` subtypes (ADR 0018).
    fn claude_lines(&self) -> Vec<Value> {
        let mut lines = self.lines();
        lines.retain(|line| {
            !matches!(
                line["subtype"].as_str(),
                Some("cache_turn" | "security" | "judge")
            )
        });
        lines
    }
}

struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        // The sandbox is on by default: the binary is its helper, as in a real run.
        tmrw_sandbox::set_helper(env!("CARGO_BIN_EXE_tmrw"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("work")).unwrap();
        Self { dir }
    }

    fn work(&self) -> std::path::PathBuf {
        self.dir.path().join("work")
    }

    async fn run(&self, args: &[&str], provider: &Arc<Scripted>) -> Outcome {
        self.run_with_stdin(args, None, provider).await
    }

    async fn run_with_stdin(
        &self,
        args: &[&str],
        stdin: Option<&str>,
        provider: &Arc<Scripted>,
    ) -> Outcome {
        let stdin = stdin.map(|text| Stdin::from(text.to_owned()));
        self.run_piped(args, stdin, provider).await
    }

    async fn run_piped(
        &self,
        args: &[&str],
        stdin: Option<Stdin>,
        provider: &Arc<Scripted>,
    ) -> Outcome {
        self.run_vars(args, stdin, &[], provider).await
    }

    /// A run with `vars` beside `HOME`.
    async fn run_vars(
        &self,
        args: &[&str],
        stdin: Option<Stdin>,
        vars: &[(&str, &str)],
        provider: &Arc<Scripted>,
    ) -> Outcome {
        let cli = Cli::try_parse_from(["tmrw", "-p"].into_iter().chain(args.iter().copied()))
            .expect("the test arguments parse");
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(
            cli,
            Env {
                cwd: self.work(),
                journal: self.dir.path().join("data").join("journal.db"),
                stdin,
                // No `~/.claude.json` of the developer leaks into the run; the bundled skills
                // stay out of the listings unless a test asks for them.
                vars: [("CLAUDE_CODE_DISABLE_BUNDLED_SKILLS", "1")]
                    .iter()
                    .chain(vars)
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .chain([(
                        "HOME".to_string(),
                        self.dir.path().join("home").display().to_string(),
                    )])
                    .collect(),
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
        Outcome {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }
}

// --- Shape comparison against the recorded Claude Code output -------------------------------

fn fixture(name: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude")
            .join(name),
    )
    .unwrap()
}

fn fixture_lines(name: &str) -> Vec<Value> {
    fixture(name)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Object contents that depend on the call, not on the format.
const OPAQUE: [&str; 2] = ["message.content[].input", "permission_denials[].tool_input"];

/// The fields tmrw adds, which the clients of Claude Code ignore: what refused a call (decision
/// of 2026-12-02).
const EXTENSIONS: [&str; 1] = ["permission_denials[].refusal"];

/// Every key of `actual` must exist in the recorded `expected` with the same JSON type (`null`
/// stands for "absent value" on either side), at any depth.
fn check_shape(actual: &Value, expected: &Value, path: &str, problems: &mut Vec<String>) {
    if OPAQUE.contains(&path) || actual.is_null() || expected.is_null() {
        return;
    }
    if kind(actual) != kind(expected) {
        problems.push(format!(
            "{path}: {} where Claude Code has {}",
            kind(actual),
            kind(expected)
        ));
        return;
    }
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) if path == "modelUsage" => {
            // Keyed by the model name, so compare the per-model objects.
            if let (Some(a), Some(e)) = (actual.values().next(), expected.values().next()) {
                check_shape(a, e, "modelUsage.*", problems);
            }
        }
        (Value::Object(actual), Value::Object(expected)) => {
            for (key, value) in actual {
                let at = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match expected.get(key) {
                    Some(expected) => check_shape(value, expected, &at, problems),
                    None if EXTENSIONS.contains(&at.as_str()) => {}
                    None => problems.push(format!("{at}: not a Claude Code field")),
                }
            }
        }
        (Value::Array(actual), Value::Array(expected)) => {
            for item in actual {
                let same_type = expected
                    .iter()
                    .find(|e| item.get("type").is_some() && e.get("type") == item.get("type"))
                    .or(expected.first());
                match same_type {
                    Some(expected) => check_shape(item, expected, &format!("{path}[]"), problems),
                    None => problems.push(format!("{path}[]: Claude Code has no element")),
                }
            }
        }
        _ => {}
    }
}

/// The keys scripts rely on, per line type; only those the recorded line has are required.
fn required(line: &Value) -> &'static [&'static str] {
    match (line["type"].as_str(), line["subtype"].as_str()) {
        (Some("system"), _) => &[
            "type",
            "subtype",
            "cwd",
            "session_id",
            "tools",
            "mcp_servers",
            "model",
            "permissionMode",
            "slash_commands",
            "apiKeySource",
            "claude_code_version",
            "output_style",
            "uuid",
        ],
        (Some("result"), _) => &[
            "type",
            "subtype",
            "is_error",
            "duration_ms",
            "duration_api_ms",
            "num_turns",
            "result",
            "stop_reason",
            "session_id",
            "total_cost_usd",
            "usage",
            "modelUsage",
            "permission_denials",
            "terminal_reason",
            "uuid",
        ],
        _ => &[
            "type",
            "message",
            "parent_tool_use_id",
            "session_id",
            "uuid",
        ],
    }
}

/// `system:init`, `assistant:tool_use`, `user:tool_result`, `result:success`, ... or `None` for
/// what tmrw never prints (thinking, rate limits, token estimates).
fn label(line: &Value) -> Option<String> {
    let ty = line["type"].as_str().unwrap();
    match ty {
        "system" if line["subtype"] != "init" => None,
        "rate_limit_event" => None,
        "assistant" | "user" => {
            let block = line["message"]["content"][0]["type"].as_str().unwrap();
            (block != "thinking").then(|| format!("{ty}:{block}"))
        }
        _ => Some(format!("{ty}:{}", line["subtype"].as_str().unwrap())),
    }
}

fn problems(actual: &Value, expected: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    check_shape(actual, expected, "", &mut problems);
    for key in required(expected) {
        if expected.get(*key).is_some() && actual.get(*key).is_none() {
            problems.push(format!("{key}: missing"));
        }
    }
    problems
}

fn assert_same_shape(actual: &Value, expected: &Value) {
    let problems = problems(actual, expected);
    assert!(problems.is_empty(), "{problems:#?}\nactual: {actual}");
}

/// The line types come in the order of `recorded`, and each line has the shape of at least one
/// recorded line of the same kind (Claude Code omits some fields per tool, e.g. `is_error`).
fn assert_stream_matches(actual: &[Value], recorded: &[Value]) {
    let labels = |lines: &[Value]| lines.iter().filter_map(label).collect::<Vec<_>>();
    assert_eq!(labels(actual), labels(recorded));
    let pool = [
        "stream_json_read.jsonl",
        "stream_json_denied.jsonl",
        "stream_json_max_turns.jsonl",
    ]
    .into_iter()
    .flat_map(fixture_lines)
    .collect::<Vec<_>>();
    for line in actual {
        let kind = label(line);
        let candidates = pool
            .iter()
            .filter(|candidate| label(candidate) == kind)
            .collect::<Vec<_>>();
        let attempts = candidates
            .iter()
            .map(|candidate| problems(line, candidate))
            .collect::<Vec<_>>();
        assert!(
            attempts.iter().any(Vec::is_empty),
            "{kind:?}: {attempts:#?}\nactual: {line}"
        );
    }
}

// --- text, json, stream-json ------------------------------------------------------------------

#[tokio::test]
async fn text_prints_the_answer_and_exits_zero() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("Hello there")]);

    let outcome = sandbox.run(&["hi"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(outcome.out, "Hello there\n");
    assert_eq!(outcome.err, "");
    let request = &provider.requests()[0];
    assert_eq!(request.model, tmrw_config::default_model());
    // The working directory opens the conversation, out of the system prompt that sessions in
    // other worktrees share in the cache.
    assert!(!request.system.contains("Working directory:"));
    let opening = request.messages.first().unwrap().content_json();
    assert!(opening.contains("Primary working directory: "), "{opening}");
}

#[tokio::test]
async fn stream_json_gives_the_cache_of_each_call_before_its_message() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("Ok.")]);

    let outcome = sandbox
        .run(
            &["say ok", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let lines = outcome.lines();
    let at = lines
        .iter()
        .position(|line| line["subtype"] == "cache_turn")
        .expect("a cache_turn line");
    let turn = &lines[at];
    assert_eq!(turn["type"], "system");
    assert_eq!(turn["cache_read_input_tokens"], 7);
    assert_eq!(turn["cache_creation_input_tokens"], 3);
    assert_eq!(turn["input_tokens"], 10);
    assert_eq!(turn["hit_rate"], 0.35);
    assert_eq!(lines[at + 1]["type"], "assistant");
}

#[tokio::test]
async fn json_prints_one_result_object_like_claude() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("Ok.")]);

    let outcome = sandbox
        .run(&["say ok", "--output-format", "json"], &provider)
        .await;

    assert_eq!(outcome.code, 0);
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    let recorded = serde_json::from_str::<Value>(&fixture("json_success.json")).unwrap();
    assert_same_shape(&result, &recorded);
    assert_eq!(result["type"], "result");
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["result"], "Ok.");
    assert_eq!(result["num_turns"], 1);
    assert_eq!(result["stop_reason"], "end_turn");
    assert_eq!(result["usage"]["input_tokens"], 10);
    assert_eq!(result["usage"]["output_tokens"], 4);
    assert_eq!(result["permission_denials"], json!([]));
    assert_eq!(
        result["usage"]["cache_creation"]["ephemeral_1h_input_tokens"],
        2
    );
    assert_eq!(
        result["usage"]["cache_creation"]["ephemeral_5m_input_tokens"],
        1
    );
    let model = result["modelUsage"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    let cost = usage(10, 4)
        .cost_usd(model)
        .expect("the default model has a price");
    for reported in [
        &result["total_cost_usd"],
        &result["modelUsage"][model]["costUSD"],
    ] {
        let reported = reported.as_f64().unwrap();
        assert!((reported - cost).abs() < 1e-12, "{reported} != {cost}");
    }
}

#[tokio::test]
async fn stream_json_with_a_tool_matches_the_recorded_sequence_and_shapes() {
    let sandbox = Sandbox::new();
    let note = sandbox.work().join("notes.txt");
    std::fs::write(&note, "hello from the fixture\n").unwrap();
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "Read", json!({ "file_path": note })),
        text_reply("It says hello."),
    ]);

    let outcome = sandbox
        .run(
            &["read it", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let lines = outcome.claude_lines();
    assert_stream_matches(&lines, &fixture_lines("stream_json_read.jsonl"));
    assert_eq!(
        lines[0]["tools"],
        json!([
            "Read",
            "Grep",
            "Glob",
            "Bash",
            "Edit",
            "Write",
            "WebFetch",
            "NotebookEdit",
            "TaskStop",
            "CronCreate",
            "CronDelete",
            "CronList",
            "SendMessage",
            "ListAgents",
            "Skill",
            "Task",
            "ToolSearch",
            "Artifact",
            "EnterWorktree",
            "ExitWorktree",
            "Monitor",
            "PushNotification",
            "ReportFindings",
            "TaskCreate",
            "TaskGet",
            "TaskList",
            "TaskUpdate",
            "TeamCreate",
            "TeamDelete",
            "Workflow"
        ])
    );
    assert_eq!(lines[0]["permissionMode"], "default");
    let session = lines[0]["session_id"].as_str().unwrap();
    assert!(lines.iter().all(|line| line["session_id"] == session));
    assert_eq!(lines[1]["message"]["content"][0]["id"], "toolu_1");
    assert_eq!(lines[2]["message"]["content"][0]["tool_use_id"], "toolu_1");
    assert!(
        lines[2]["message"]["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("hello from the fixture")
    );
    let result = lines.last().unwrap();
    assert_eq!(result["result"], "It says hello.");
    assert_eq!(result["num_turns"], 2);
    assert_eq!(result["usage"]["input_tokens"], 30);
}

#[tokio::test]
async fn text_prints_only_the_final_answer_like_claude() {
    let sandbox = Sandbox::new();
    let mut first = vec![Ok(StreamEvent::TextDelta {
        text: "Looking.".into(),
    })];
    first.extend(tool_reply("t1", "Glob", json!({ "pattern": "*.nothing" })));
    let provider = Scripted::new(vec![first, text_reply("Found nothing")]);

    let outcome = sandbox.run(&["look"], &provider).await;

    assert_eq!(outcome.out, "Found nothing\n");
}

// --- permissions ------------------------------------------------------------------------------

fn touch_script(marker: &Path) -> Vec<Script> {
    vec![
        tool_reply(
            "toolu_1",
            "Bash",
            json!({ "command": format!("touch {}", marker.display()) }),
        ),
        text_reply("done"),
    ]
}

#[tokio::test]
async fn a_tool_that_needs_approval_is_refused_in_default_mode_with_exit_zero() {
    let sandbox = Sandbox::new();
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(touch_script(&marker));

    let outcome = sandbox
        .run(
            &["touch it", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;

    // Claude Code exits 0 here: the refusal goes back to the model, which answers.
    assert_eq!(outcome.code, 0);
    assert!(!marker.exists());
    let lines = outcome.claude_lines();
    assert_stream_matches(&lines, &fixture_lines("stream_json_denied.jsonl"));
    let tool_result = &lines[2]["message"]["content"][0];
    assert_eq!(tool_result["is_error"], true);
    let result = lines.last().unwrap();
    assert_eq!(result["subtype"], "success");
    let denials = result["permission_denials"].as_array().unwrap();
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0]["tool_name"], "Bash");
    assert_eq!(denials[0]["tool_use_id"], "toolu_1");
    assert_eq!(
        denials[0]["tool_input"]["command"],
        format!("touch {}", marker.display())
    );
    // tmrw says what refused it: nobody could answer.
    assert_eq!(denials[0]["refusal"], json!({ "source": "unanswered" }));
    let recorded = fixture_lines("stream_json_denied.jsonl");
    // Claude Code's fields have its shape; `refusal` is tmrw's own.
    let mut theirs = denials[0].clone();
    theirs.as_object_mut().unwrap().remove("refusal");
    assert_same_shape(&theirs, &recorded.last().unwrap()["permission_denials"][0]);
}

/// The text of the system messages of `request`, in order.
fn system_texts(request: &Request) -> Vec<String> {
    request
        .messages
        .messages()
        .into_iter()
        .filter(|message| message.role() == Role::System)
        .flat_map(|message| message.message().content)
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn plan_mode_tells_the_model_its_rules_after_the_prompt_and_refuses_file_changes() {
    let sandbox = Sandbox::new();
    let target = sandbox.work().join("a.txt");
    let provider = Scripted::declaring(
        vec![
            tool_reply(
                "toolu_1",
                "Write",
                json!({ "file_path": target, "content": "x" }),
            ),
            tool_reply("toolu_2", "ExitPlanMode", json!({})),
            text_reply("Here is the plan."),
        ],
        Capabilities {
            cache: CacheMode::Breakpoints,
            deferred_tools: true,
            system_messages: true,
            ..Capabilities::default()
        },
    );

    let outcome = sandbox
        .run(
            &[
                "plan the fix",
                "--permission-mode",
                "plan",
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(!target.exists());
    let requests = provider.requests();
    // Claude Code disables both tools in `-p`: nobody is there to approve.
    let names = requests[0]
        .tools
        .iter()
        .map(|spec| spec.name.as_str())
        .collect::<Vec<_>>();
    assert!(!names.contains(&"EnterPlanMode") && !names.contains(&"ExitPlanMode"));
    let last = requests[0].messages.last().unwrap().role();
    assert_eq!(last, Role::System, "after the prompt");
    let told = system_texts(&requests[0]);
    assert_eq!(told.len(), 1);
    assert!(told[0].starts_with("Plan mode is active."), "{}", told[0]);
    let plans = sandbox.dir.path().join("home/.config/tmrw/plans");
    assert!(
        told[0].contains(&format!(
            "No plan file exists yet. You should create your plan at {}/plan-the-fix-",
            plans.display()
        )),
        "{}",
        told[0]
    );
    // The rules are told once: nothing follows the refusal.
    assert_eq!(system_texts(&requests[1]), told);
    let results = requests[1].messages.last().unwrap().message().content;
    match &results[0] {
        ContentBlock::ToolResult {
            content, is_error, ..
        } => {
            assert!(is_error);
            assert_eq!(
                content.text(),
                format!("Cannot write to {} while in plan mode.", target.display())
            );
        }
        other => panic!("{other:?}"),
    }
    let exit = requests[2].messages.last().unwrap().message().content;
    match &exit[0] {
        ContentBlock::ToolResult {
            content, is_error, ..
        } => {
            assert!(is_error);
            assert_eq!(
                content.text(),
                "Error: No such tool available: ExitPlanMode. ExitPlanMode is disabled for this \
                 session, in subagents as well as here."
            );
        }
        other => panic!("{other:?}"),
    }
    let result: Value = serde_json::from_str(outcome.out.trim()).unwrap();
    assert_eq!(result["permission_denials"][0]["tool_name"], "Write");
    assert_eq!(
        result["permission_denials"][0]["refusal"],
        json!({ "source": "mode" })
    );
}

#[tokio::test]
async fn allowed_tools_let_a_matching_command_run() {
    let sandbox = Sandbox::new();
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(touch_script(&marker));

    let outcome = sandbox
        .run(
            &["touch it", "--allowedTools", "Bash(touch:*),Read"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0);
    assert!(marker.exists());
}

#[tokio::test]
async fn disallowed_tools_win_over_bypass_permissions() {
    let sandbox = Sandbox::new();
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(touch_script(&marker));

    let outcome = sandbox
        .run(
            &[
                "touch it",
                "--permission-mode",
                "bypassPermissions",
                "--disallowedTools",
                "Bash(touch:*)",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0);
    assert!(!marker.exists());
}

#[tokio::test]
async fn bypass_allows_without_a_rule_and_accept_edits_still_refuses_bash() {
    for (mode, created) in [("bypassPermissions", true), ("acceptEdits", false)] {
        let sandbox = Sandbox::new();
        let marker = sandbox.work().join("created.txt");
        let provider = Scripted::new(touch_script(&marker));

        let outcome = sandbox
            .run(&["touch it", "--permission-mode", mode], &provider)
            .await;

        assert_eq!(outcome.code, 0, "{mode}");
        assert_eq!(marker.exists(), created, "{mode}");
    }
}

fn write_project_settings(sandbox: &Sandbox, file: &str, content: &str) {
    std::fs::create_dir_all(sandbox.work().join(".claude")).unwrap();
    std::fs::write(sandbox.work().join(".claude").join(file), content).unwrap();
}

#[tokio::test]
async fn project_settings_allow_and_deny_rules_apply() {
    let sandbox = Sandbox::new();
    write_project_settings(
        &sandbox,
        "settings.json",
        r#"{"permissions":{"allow":["Bash(touch:*)"]}}"#,
    );
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(touch_script(&marker));

    sandbox.run(&["touch it"], &provider).await;
    assert!(marker.exists());

    // A local deny wins over the project allow and over `bypassPermissions`.
    let sandbox = Sandbox::new();
    write_project_settings(
        &sandbox,
        "settings.json",
        r#"{"permissions":{"allow":["Bash(touch:*)"]}}"#,
    );
    write_project_settings(
        &sandbox,
        "settings.local.json",
        r#"{"permissions":{"deny":["Bash(touch:*)"]}}"#,
    );
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(touch_script(&marker));

    let outcome = sandbox
        .run(
            &[
                "touch it",
                "--permission-mode",
                "bypassPermissions",
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0);
    assert!(!marker.exists());
    // The refusal names the rule and the file that holds it.
    let result = &outcome.lines()[0];
    let refusal = &result["permission_denials"][0]["refusal"];
    assert_eq!(refusal["source"], "rule");
    assert_eq!(refusal["rule"], "Bash(touch:*)");
    let file = refusal["file"].as_str().unwrap();
    assert!(file.ends_with(".claude/settings.local.json"), "{file}");
}

#[tokio::test]
async fn a_compound_command_is_refused_when_one_part_is_not_allowed() {
    let sandbox = Sandbox::new();
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(vec![
        tool_reply(
            "toolu_1",
            "Bash",
            json!({ "command": format!("touch {} && touch {}.2", marker.display(), marker.display()) }),
        ),
        text_reply("done"),
    ]);

    sandbox
        .run(
            &[
                "touch it",
                "--allowedTools",
                &format!("Bash(touch {})", marker.display()),
            ],
            &provider,
        )
        .await;

    assert!(!marker.exists(), "no part of a refused command runs");
}

// --- max turns --------------------------------------------------------------------------------

#[tokio::test]
async fn the_settings_name_the_mode_to_start_in_unless_a_flag_does() {
    let sandbox = Sandbox::new();
    let write = |path: std::path::PathBuf, mode: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            json!({ "permissions": { "defaultMode": mode } }).to_string(),
        )
        .unwrap();
    };
    write(
        sandbox.dir.path().join("home/.claude/settings.json"),
        "plan",
    );
    write(
        sandbox.dir.path().join("home/.config/tmrw/tmrw.jsonc"),
        "dontAsk",
    );
    // The local settings are the most specific, though read before tmrw's user file.
    write(
        sandbox.work().join(".claude/settings.local.json"),
        "acceptEdits",
    );
    // A cloned repository cannot start the session in bypass.
    write(
        sandbox.work().join(".claude/settings.json"),
        "bypassPermissions",
    );
    let provider = Scripted::new(vec![text_reply("a"), text_reply("b")]);
    let stream = ["hi", "--output-format", "stream-json", "--verbose"];

    let from_settings = sandbox.run(&stream, &provider).await;
    let from_flag = sandbox
        .run(
            &[&stream[..], &["--permission-mode", "plan"]].concat(),
            &provider,
        )
        .await;

    assert_eq!(from_settings.lines()[0]["permissionMode"], "acceptEdits");
    assert_eq!(from_flag.lines()[0]["permissionMode"], "plan");
}

/// A resumed session goes on in the mode it was left in, unless the command line names one; a
/// `bypassPermissions` it was left in needs what allows it in this run too.
#[tokio::test]
async fn a_resume_takes_back_the_mode_the_session_was_left_in() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new((0..8).map(|_| text_reply("ok")).collect());
    let stream = ["hi", "--output-format", "stream-json", "--verbose"];
    let mode = |outcome: &Outcome| outcome.lines()[0]["permissionMode"].clone();
    let run = |extra: &'static [&'static str]| {
        let args = [&stream[..], extra].concat();
        let (sandbox, provider) = (&sandbox, &provider);
        // Boxed: eight runs inlined in one future overflow the test thread's stack in debug.
        Box::pin(async move { sandbox.run(&args, provider).await })
    };

    run(&["--permission-mode", "plan"]).await;
    assert_eq!(mode(&run(&["--continue"]).await), "plan");
    run(&["--continue", "--permission-mode", "acceptEdits"]).await;
    assert_eq!(mode(&run(&["--continue"]).await), "acceptEdits");

    run(&["--continue", "--dangerously-skip-permissions"]).await;
    assert_eq!(
        mode(&run(&["--continue"]).await),
        "default",
        "a bypass is not taken back without what allows it"
    );
    run(&["--continue", "--dangerously-skip-permissions"]).await;
    let allowed = run(&["--continue", "--allow-dangerously-skip-permissions"]).await;
    assert_eq!(mode(&allowed), "bypassPermissions");
}

#[tokio::test]
async fn max_turns_stops_after_the_tools_ran_with_exit_one() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "Bash", json!({ "command": "echo hi" })),
        text_reply("never asked"),
    ]);

    let outcome = sandbox
        .run(
            &[
                "echo",
                "--max-turns",
                "1",
                "--allowedTools",
                "Bash",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 1);
    assert_eq!(provider.requests().len(), 1, "no second model call");
    let lines = outcome.claude_lines();
    assert_stream_matches(&lines, &fixture_lines("stream_json_max_turns.jsonl"));
    let result = lines.last().unwrap();
    assert_eq!(result["subtype"], "error_max_turns");
    assert_eq!(result["is_error"], true);
    assert_eq!(result["terminal_reason"], "max_turns");
    assert_eq!(result["num_turns"], 2);
    assert_eq!(result["stop_reason"], "tool_use");
    assert_eq!(
        result["errors"],
        json!(["Reached maximum number of turns (1)"])
    );
    assert!(result.get("result").is_none());
}

#[tokio::test]
async fn max_turns_in_text_mode_reports_on_stdout_like_claude() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![tool_reply(
        "toolu_1",
        "Glob",
        json!({ "pattern": "*" }),
    )]);

    let outcome = sandbox.run(&["go", "--max-turns", "1"], &provider).await;

    assert_eq!(outcome.code, 1);
    // Claude Code prints it on stdout, with no newline.
    assert_eq!(outcome.out, "Error: Reached max turns (1)");
    assert_eq!(outcome.err, "");
}

// --- journal, resume, continue ----------------------------------------------------------------

#[tokio::test]
async fn resume_keeps_the_session_and_sends_the_journaled_history() {
    let sandbox = Sandbox::new();
    let first = Scripted::new(vec![text_reply("Ok.")]);
    let opening = sandbox
        .run(&["say ok", "--output-format", "json"], &first)
        .await;
    let session = serde_json::from_str::<Value>(&opening.out).unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    let second = Scripted::new(vec![text_reply("You asked for ok.")]);
    let outcome = sandbox
        .run(
            &[
                "which word?",
                "--resume",
                &session,
                "--output-format",
                "json",
            ],
            &second,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_same_shape(
        &result,
        &serde_json::from_str::<Value>(&fixture("json_resume.json")).unwrap(),
    );
    assert_eq!(result["session_id"], session.as_str());
    assert_eq!(result["num_turns"], 1);
    let sent = told_messages(&second.requests()[0]);
    // The prompts, after the context block that opens the conversation.
    let texts = sent
        .iter()
        .map(|message| match message.content.last().unwrap() {
            ContentBlock::Text { text, .. } => text.as_str(),
            other => panic!("{other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(texts, ["say ok", "Ok.", "which word?"]);
}

#[tokio::test]
async fn resume_replays_tool_calls_and_results_exactly() {
    let sandbox = Sandbox::new();
    let first = Scripted::new(vec![
        tool_reply("toolu_1", "Glob", json!({ "pattern": "*.nothing" })),
        text_reply("none"),
    ]);
    sandbox
        .run(
            &[
                "find",
                "--session-id",
                "11111111-1111-4111-8111-111111111111",
            ],
            &first,
        )
        .await;

    let second = Scripted::new(vec![text_reply("again")]);
    sandbox
        .run(
            &["more", "--resume", "11111111-1111-4111-8111-111111111111"],
            &second,
        )
        .await;

    let sent = messages_of(&second.requests()[0]);
    assert_eq!(sent.len(), 5);
    assert!(matches!(
        &sent[1].content[0],
        ContentBlock::ToolUse { id, name, .. } if id == "toolu_1" && name == "Glob"
    ));
    assert!(matches!(
        &sent[2].content[0],
        ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "toolu_1"
    ));
}

#[tokio::test]
async fn continue_picks_the_latest_session_of_the_cwd() {
    let sandbox = Sandbox::new();
    for (id, word) in [
        ("11111111-1111-4111-8111-111111111111", "first"),
        ("22222222-2222-4222-8222-222222222222", "second"),
    ] {
        let provider = Scripted::new(vec![text_reply("ok")]);
        sandbox.run(&[word, "--session-id", id], &provider).await;
    }

    let provider = Scripted::new(vec![text_reply("ok")]);
    let outcome = sandbox
        .run(
            &["third", "--continue", "--output-format", "json"],
            &provider,
        )
        .await;

    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["session_id"], "22222222-2222-4222-8222-222222222222");
    assert_eq!(provider.requests()[0].messages.len(), 3);
}

/// A `CLAUDE.md` changed while no session ran is told after the first prompt of the resume, the
/// context message of the first session kept as it was.
#[tokio::test]
async fn an_instruction_file_changed_between_two_sessions_is_told_at_the_resume() {
    let sandbox = Sandbox::new();
    let file = sandbox.work().join("CLAUDE.md");
    std::fs::write(&file, "Be brief.").unwrap();
    let provider = Scripted::new(vec![text_reply("ok")]);
    sandbox.run(&["first"], &provider).await;
    std::fs::write(&file, "Be thorough.").unwrap();

    let provider = Scripted::new(vec![text_reply("ok"), text_reply("ok")]);
    let outcome = sandbox.run(&["second", "--continue"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let sent = requests[0]
        .messages
        .iter()
        .map(|message| message.content_json())
        .collect::<Vec<_>>();
    assert!(sent[0].contains("Be brief."), "{}", sent[0]);
    let last = sent.last().unwrap();
    assert!(last.contains("These instruction files changed"), "{last}");
    assert!(last.contains("Be thorough."), "{last}");

    let provider = Scripted::new(vec![text_reply("ok")]);
    sandbox.run(&["third", "--continue"], &provider).await;
    let requests = provider.requests();
    let last = requests[0].messages.last().unwrap().content_json();
    assert!(!last.contains("These instruction files changed"), "{last}");
}

/// Writes into the journal of `sandbox` a session that a kill left as `messages`.
fn journal_killed_session(sandbox: &Sandbox, id: &str, messages: &[Message]) {
    let journal =
        tmrw_store::Journal::open(sandbox.dir.path().join("data").join("journal.db")).unwrap();
    journal
        .open_session(id, &sandbox.work().to_string_lossy())
        .unwrap();
    for message in messages {
        journal.append(id, &SharedMessage::new(message)).unwrap();
    }
}

/// The messages of a request, parsed.
/// The words that open the names of the deferred tools, told after the first prompt.
const DEFERRED_NOTICE: &str = "deferred tools are now available via ToolSearch";

/// The messages of `request`, the names of the deferred tools left out: a session told them after
/// its first prompt.
fn told_messages(request: &Request) -> Vec<Message> {
    messages_of(request)
        .into_iter()
        .filter_map(|mut message| {
            message.content.retain(|block| {
                !matches!(block, ContentBlock::Text { text, .. } if text.contains(DEFERRED_NOTICE))
            });
            (!message.content.is_empty()).then_some(message)
        })
        .collect()
}

fn messages_of(request: &Request) -> Vec<Message> {
    request
        .messages
        .iter()
        .map(SharedMessage::message)
        .collect()
}

/// A journal row, read as a message.
fn parsed(row: &tmrw_core::JournaledMessage) -> Message {
    Recorded::parse(row.role, row.json.clone())
        .unwrap()
        .into_message()
}

fn say(role: Role, text: &str) -> Message {
    Message {
        role,
        content: vec![ContentBlock::text(text)],
    }
}

fn calls(ids: &[&str]) -> Message {
    Message {
        role: Role::Assistant,
        content: ids
            .iter()
            .map(|id| ContentBlock::ToolUse {
                id: (*id).into(),
                name: "Bash".into(),
                input: json!({ "command": "sleep 30" }),
            })
            .collect(),
    }
}

/// A session journaled before the environment block goes on with the working directory at the
/// end of its system prompt, where its cached prefix has it, and gains no environment block.
#[tokio::test]
async fn a_session_journaled_before_the_environment_block_keeps_its_prefix() {
    let sandbox = Sandbox::new();
    let id = "55555555-5555-4555-8555-555555555555";
    journal_killed_session(
        &sandbox,
        id,
        &[
            say(Role::User, "first question"),
            say(Role::Assistant, "first answer"),
        ],
    );

    let provider = Scripted::new(vec![text_reply("Back.")]);
    let outcome = sandbox
        .run(
            &["go on", "--continue", "--output-format", "json"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let request = &provider.requests()[0];
    assert!(
        request.system.ends_with(&format!(
            "\n\nWorking directory: {}",
            sandbox.work().display()
        )),
        "{}",
        request.system
    );
    let opening = request.messages.first().unwrap().content_json();
    assert!(!opening.contains("# Environment"), "{opening}");
    assert!(opening.contains("first question"), "{opening}");

    // A new session opens with the block and leaves the system alone.
    let fresh = Scripted::new(vec![text_reply("Hi.")]);
    let outcome = sandbox.run(&["hello"], &fresh).await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let request = &fresh.requests()[0];
    assert!(!request.system.contains("Working directory"));
    assert!(
        request
            .messages
            .first()
            .unwrap()
            .content_json()
            .contains("# Environment")
    );
}

/// `--add-dir` opens a folder to the tools, names it in the environment and brings its skills; its
/// instruction files only with `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD`, as in Claude Code.
#[tokio::test]
async fn an_added_directory_is_named_in_the_environment_and_brings_its_skills() {
    let sandbox = Sandbox::new();
    let shared = sandbox.dir.path().join("shared");
    let skill = shared.join(".claude/skills/deploy");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Deploys the app\n---\nDeploy.\n",
    )
    .unwrap();
    std::fs::write(shared.join("CLAUDE.md"), "Shared rules.").unwrap();
    let dir = shared.display().to_string();
    let reply = || {
        vec![
            tool_reply(
                "toolu_1",
                "Write",
                json!({ "file_path": shared.join("out.txt"), "content": "x" }),
            ),
            text_reply("done"),
        ]
    };

    let provider = Scripted::new(reply());
    let outcome = sandbox
        .run(
            &["go", "--permission-mode", "acceptEdits", "--add-dir", &dir],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let opening = requests[0].messages.first().unwrap().content_json();
    assert!(
        opening.contains(&format!(
            "Additional working directories:\\n  - {dir}\\n - Platform:"
        )),
        "{opening}"
    );
    assert!(!opening.contains("Shared rules."), "{opening}");
    let skill = requests[0]
        .tools
        .iter()
        .find(|t| t.name == "Skill")
        .unwrap();
    assert!(skill.description.contains("deploy: Deploys the app"));
    assert_eq!(
        std::fs::read_to_string(shared.join("out.txt")).unwrap(),
        "x"
    );

    let provider = Scripted::new(vec![text_reply("ok")]);
    let outcome = sandbox
        .run_vars(
            &["go", "--add-dir", &dir],
            None,
            &[("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD", "1")],
            &provider,
        )
        .await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let opening = requests[0].messages.first().unwrap().content_json();
    assert!(opening.contains("Shared rules."), "{opening}");
}

/// A journal message that cannot be read stops the resume: no silent loss of part of the history.
#[tokio::test]
async fn continue_refuses_a_session_whose_journal_has_an_unreadable_message() {
    let sandbox = Sandbox::new();
    let id = "44444444-4444-4444-8444-444444444444";
    journal_killed_session(&sandbox, id, &[say(Role::User, "first question")]);
    rusqlite::Connection::open(sandbox.dir.path().join("data").join("journal.db"))
        .unwrap()
        .execute(
            "INSERT INTO messages (session_id, role, content, created_at)
             VALUES (?1, 'assistant', 'not json', 0)",
            [id],
        )
        .unwrap();

    let provider = Scripted::new(vec![text_reply("never sent")]);
    let outcome = sandbox
        .run(
            &["go on", "--continue", "--output-format", "json"],
            &provider,
        )
        .await;

    assert_ne!(outcome.code, 0);
    assert!(
        outcome.err.contains("cannot read the journal"),
        "{}",
        outcome.err
    );
    assert!(outcome.err.contains(id), "{}", outcome.err);
    assert!(outcome.err.contains("message 2"), "{}", outcome.err);
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn continue_after_a_kill_during_a_tool_call_answers_the_orphan_call() {
    let sandbox = Sandbox::new();
    let id = "33333333-3333-4333-8333-333333333333";
    journal_killed_session(
        &sandbox,
        id,
        &[say(Role::User, "wait"), calls(&["toolu_a", "toolu_b"])],
    );

    let provider = Scripted::new(vec![text_reply("ok"), text_reply("ok again")]);
    let outcome = sandbox
        .run(
            &["go on", "--continue", "--output-format", "json"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let sent = told_messages(&provider.requests()[0]);
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2].role, Role::User);
    assert_eq!(
        sent[2].content,
        vec![
            ContentBlock::ToolResult {
                tool_use_id: "toolu_a".into(),
                content: tmrw_store::INTERRUPTED.into(),
                is_error: true,
            },
            ContentBlock::ToolResult {
                tool_use_id: "toolu_b".into(),
                content: tmrw_store::INTERRUPTED.into(),
                is_error: true,
            },
            ContentBlock::text("go on"),
        ]
    );

    // The next resume sends the same prefix, and the journal holds each message once.
    let again = sandbox
        .run(
            &["and now", "--continue", "--output-format", "json"],
            &provider,
        )
        .await;
    assert_eq!(again.code, 0, "{}", again.err);
    let resent = told_messages(&provider.requests()[1]);
    assert_eq!(resent.len(), 5);
    assert_eq!(resent[..3], sent[..]);
    let journal =
        tmrw_store::Journal::open(sandbox.dir.path().join("data").join("journal.db")).unwrap();
    // The names of the deferred tools, told after "go on", are a message of their own.
    assert_eq!(journal.messages(id).unwrap().len(), 7);
    // Each opening of the session records the version of its prompt.
    let versions = journal.prompt_versions(id).unwrap();
    assert!(!versions.is_empty());
    assert!(
        versions.iter().all(|version| version.starts_with("core-")),
        "{versions:?}"
    );
}

#[tokio::test]
async fn continue_after_a_kill_while_the_model_was_answering_keeps_the_roles_alternating() {
    let sandbox = Sandbox::new();
    let id = "44444444-4444-4444-8444-444444444444";
    journal_killed_session(&sandbox, id, &[say(Role::User, "first question")]);

    let provider = Scripted::new(vec![text_reply("ok")]);
    let outcome = sandbox
        .run(&["are you there", "--continue"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let sent = told_messages(&provider.requests()[0]);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].content,
        vec![
            ContentBlock::text("first question"),
            ContentBlock::text("are you there"),
        ]
    );
}

#[tokio::test]
async fn ansi_sequences_in_a_tool_output_never_reach_the_model() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![
        tool_reply(
            "toolu_1",
            "Bash",
            json!({ "command": "printf '\\033[1;31mred\\033[0m \\033]0;title\\007plain'" }),
        ),
        text_reply("done"),
    ]);

    let outcome = sandbox
        .run(
            &[
                "colors",
                "--allowedTools",
                "Bash",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let sent = &provider.requests()[1];
    assert_eq!(tool_results(sent), [("red plain".to_string(), false)]);
    assert!(!outcome.out.contains("\\u001b"), "{}", outcome.out);
}

// --- inputs and options -----------------------------------------------------------------------

#[tokio::test]
async fn the_prompt_can_come_from_stdin() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("ok")]);

    let outcome = sandbox
        .run_with_stdin(&[], Some("from stdin\n"), &provider)
        .await;

    assert_eq!(outcome.code, 0);
    assert!(matches!(
        told_messages(&provider.requests()[0])[0].content.last(),
        Some(ContentBlock::Text { text, .. }) if text == "from stdin\n"
    ));
}

fn user_line(content: Value) -> String {
    format!(
        "{}\n",
        json!({ "type": "user", "message": { "role": "user", "content": content } })
    )
}

fn png_block() -> Value {
    json!({
        "type": "image",
        "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" },
    })
}

#[tokio::test]
async fn a_stream_json_message_brings_its_images_to_the_model() {
    let sandbox = Sandbox::new();
    let seeing = Capabilities {
        images: true,
        ..Capabilities::default()
    };
    let cases = [
        user_line(json!([
            { "type": "text", "text": "what is it?" },
            png_block(),
        ])),
        // Claude Code writes a line per message, with blank lines tolerated.
        format!(
            "\n{}\n",
            user_line(json!([png_block(), { "type": "text", "text": "what is it?" }]))
        ),
    ];
    for stdin in cases {
        let provider = Scripted::declaring(vec![text_reply("a cat")], seeing);

        let outcome = sandbox
            .run_with_stdin(&STREAM_IO, Some(&stdin), &provider)
            .await;

        assert_eq!(outcome.code, 0, "{}", outcome.err);
        let blocks: Vec<ContentBlock> = messages_of(&provider.requests()[0])
            .into_iter()
            .flat_map(|message| message.content)
            .collect();
        assert!(
            blocks.contains(&ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "iVBORw0KGgo=".into(),
                },
            }),
            "{blocks:?}"
        );
        assert!(
            blocks.contains(&ContentBlock::text("what is it?")),
            "{blocks:?}"
        );
    }
}

#[tokio::test]
async fn a_stream_json_message_may_be_a_plain_text() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("ok")]);

    let outcome = sandbox
        .run_with_stdin(&STREAM_IO, Some(&user_line(json!("just text"))), &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(matches!(
        told_messages(&provider.requests()[0])[0].content.last(),
        Some(ContentBlock::Text { text, .. }) if text == "just text"
    ));
}

#[tokio::test]
async fn successive_stream_json_messages_are_successive_turns_of_one_conversation() {
    let sandbox = Sandbox::new();
    let stdin = format!("{}\n{}", user_line(json!("one")), user_line(json!("two")));
    let provider = Scripted::new(vec![text_reply("first"), text_reply("second")]);

    let outcome = sandbox
        .run_with_stdin(
            &[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            Some(&stdin),
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let second = messages_of(&requests[1]);
    let texts: Vec<&str> = second
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(texts.contains(&"one") && texts.contains(&"first") && texts.contains(&"two"));
    let lines = outcome.lines();
    let results: Vec<&Value> = lines
        .iter()
        .filter(|line| line["type"] == "result")
        .collect();
    assert_eq!(results.len(), 2, "{lines:?}");
    assert_eq!(results[0]["result"], "first");
    assert_eq!(results[1]["result"], "second");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line["subtype"] == "init")
            .count(),
        1
    );
}

#[tokio::test]
async fn an_sdk_client_is_answered_its_initialize_and_refused_what_tmrw_does_not_handle() {
    let sandbox = Sandbox::new();
    write_project_settings(&sandbox, "settings.json", r#"{"outputStyle": "Concise"}"#);
    let control = |id: &str, subtype: &str| {
        json!({ "type": "control_request", "request_id": id, "request": { "subtype": subtype } })
            .to_string()
            + "\n"
    };
    let set = json!({ "type": "control_request", "request_id": "r3", "request": {
        "subtype": "mcp_set_servers",
        "servers": { "bad": { "type": "ftp" } },
    }});
    let stdin = control("r1", "initialize")
        + &control("r2", "no_such_request")
        + &set.to_string()
        + "\n"
        + &user_line(json!("hi"));
    let provider = Scripted::new(vec![text_reply("hello")]);

    let outcome = sandbox
        .run_with_stdin(&STREAM_IO, Some(&stdin), &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let lines = outcome.lines();
    assert_eq!(lines[0]["type"], "control_response");
    assert_eq!(lines[0]["response"]["subtype"], "success");
    assert_eq!(lines[0]["response"]["request_id"], "r1");
    assert_eq!(lines[0]["response"]["response"]["commands"], json!([]));
    // Read before the session opens, `initialize` already tells the style of the settings.
    assert_eq!(lines[0]["response"]["response"]["output_style"], "Concise");
    assert!(
        lines[0]["response"]["response"]["available_output_styles"]
            .as_array()
            .unwrap()
            .contains(&json!("Explanatory"))
    );
    let refused = lines
        .iter()
        .find(|line| line["response"]["request_id"] == "r2")
        .unwrap();
    assert_eq!(refused["response"]["subtype"], "error");
    assert_eq!(
        refused["response"]["error"],
        "Unsupported control request subtype: no_such_request"
    );
    let set = lines
        .iter()
        .find(|line| line["response"]["request_id"] == "r3")
        .unwrap();
    assert_eq!(set["response"]["subtype"], "success");
    assert_eq!(set["response"]["response"]["added"], json!([]));
    assert!(set["response"]["response"]["errors"]["bad"].is_string());
    assert_eq!(outcome.result()["result"], "hello");
}

#[tokio::test]
async fn stream_json_input_needs_stream_json_output_like_claude() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("never")]);

    for format in ["text", "json"] {
        let outcome = sandbox
            .run_with_stdin(
                &["--input-format", "stream-json", "--output-format", format],
                Some(&user_line(json!("one"))),
                &provider,
            )
            .await;

        assert_eq!(outcome.code, 1);
        assert_eq!(
            outcome.err,
            "Error: --input-format=stream-json requires output-format=stream-json.\n"
        );
    }
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn a_failed_stream_json_turn_ends_the_run_before_the_next_message() {
    let sandbox = Sandbox::new();
    let stdin = format!("{}{}", user_line(json!("one")), user_line(json!("two")));
    let provider = Scripted::new(vec![
        failure(ErrorKind::Auth, "log in again"),
        text_reply("never"),
    ]);

    let outcome = sandbox
        .run_with_stdin(&STREAM_IO, Some(&stdin), &provider)
        .await;

    assert_eq!(outcome.code, 1);
    let result = outcome.result();
    assert_eq!(result["is_error"], true);
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn a_stream_json_input_that_tmrw_cannot_take_is_refused_without_calling_the_model() {
    let sandbox = Sandbox::new();
    let seeing = Capabilities {
        images: true,
        ..Capabilities::default()
    };
    let assistant = json!({ "type": "assistant", "message": { "content": "x" } }).to_string();
    let garbled = user_line(json!([{
        "type": "image",
        "source": { "type": "base64", "media_type": "image/gif", "data": "!!!" },
    }]));
    let url = user_line(json!([{
        "type": "image",
        "source": { "type": "url", "url": "https://example.com/a.png" },
    }]));
    let cases = [
        (assistant, "only messages of type \"user\""),
        ("not json\n".to_owned(), "line 1: not valid JSON"),
        (garbled, "not valid base64"),
        (url, "base64 source"),
        (
            user_line(json!([{ "type": "tool_result", "tool_use_id": "t" }])),
            "unsupported content block tool_result",
        ),
        (String::new(), "Input must be provided"),
    ];
    for (stdin, message) in cases {
        let provider = Scripted::declaring(vec![], seeing);

        let outcome = sandbox
            .run_with_stdin(&STREAM_IO, Some(&stdin), &provider)
            .await;

        assert_eq!(outcome.code, 1, "{stdin}");
        assert!(outcome.err.starts_with("Error: "), "{}", outcome.err);
        assert!(outcome.err.contains(message), "{stdin}: {}", outcome.err);
        assert!(provider.requests().is_empty());
    }
}

#[tokio::test]
async fn an_image_for_a_model_that_does_not_read_images_is_an_error_result() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("never")]);

    let outcome = sandbox
        .run_with_stdin(
            &STREAM_IO,
            Some(&user_line(json!([png_block()]))),
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 1);
    let result = outcome.result();
    assert_eq!(result["is_error"], true);
    assert!(
        result["errors"][0]
            .as_str()
            .unwrap()
            .contains("does not read images"),
        "{result}"
    );
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn model_and_system_prompt_options_reach_the_provider() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("ok")]);

    sandbox
        .run(
            &[
                "hi",
                "--model",
                "claude-opus-4-5",
                "--system-prompt",
                "Be terse.",
                "--append-system-prompt",
                "Answer in French.",
            ],
            &provider,
        )
        .await;

    let request = &provider.requests()[0];
    assert_eq!(request.model, "claude-opus-4-5");
    assert_eq!(&*request.system, "Be terse.\n\nAnswer in French.");
}

#[tokio::test]
async fn a_gpt_model_gets_apply_patch_its_prompt_layer_and_the_default_effort() {
    let sandbox = Sandbox::new();
    let patch = "*** Begin Patch\n*** Add File: made.txt\n+from gpt\n*** End Patch";
    let provider = Scripted::openai(vec![
        tool_reply("call_1", "apply_patch", json!({ "input": patch })),
        text_reply("done"),
    ]);

    let outcome = sandbox
        .run(
            &[
                "write it",
                "--model",
                "gpt-5.5",
                "--permission-mode",
                "acceptEdits",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(
        std::fs::read_to_string(sandbox.work().join("made.txt")).unwrap(),
        "from gpt\n"
    );
    let requests = provider.requests();
    let names = tool_names(&requests[0]);
    assert!(names.contains(&"apply_patch"), "{names:?}");
    assert!(
        !names.contains(&"Edit") && !names.contains(&"Write"),
        "{names:?}"
    );
    assert!(
        !names.contains(&"WebSearch"),
        "a server tool the adapter lacks: {names:?}"
    );
    assert!(requests[0].system.contains("apply_patch tool"));
    assert_eq!(requests[0].effort, Some(Effort::Medium));
    assert!(requests[0].cache_key.is_some());
    // The init line keeps its shape and lists the tools of the family.
    let init: Value = serde_json::from_str(outcome.out.lines().next().unwrap()).unwrap();
    assert_eq!(init["subtype"], "init");
    assert_eq!(init["model"], "gpt-5.5");
    assert!(
        init["tools"]
            .as_array()
            .unwrap()
            .contains(&json!("apply_patch"))
    );
    let result: Value = serde_json::from_str(outcome.out.lines().last().unwrap()).unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["is_error"], false);
}

#[tokio::test]
async fn effort_and_provider_options_reach_the_request_and_claude_keeps_edit_and_write() {
    let sandbox = Sandbox::new();
    let gpt = Scripted::openai(vec![text_reply("ok")]);
    sandbox
        .run(&["hi", "--model", "gpt-5.5", "--effort", "xhigh"], &gpt)
        .await;
    assert_eq!(gpt.requests()[0].effort, Some(Effort::XHigh));

    // A name nothing recognizes is served by the provider the flag names.
    let custom = Scripted::openai(vec![text_reply("ok")]);
    sandbox
        .run(
            &["hi", "--model", "ft:mine", "--provider", "openai"],
            &custom,
        )
        .await;
    assert!(tool_names(&custom.requests()[0]).contains(&"apply_patch"));

    let claude = Scripted::new(vec![text_reply("ok")]);
    sandbox
        .run(&["hi", "--model", "claude-opus-4-5"], &claude)
        .await;
    let request = &claude.requests()[0];
    let names = tool_names(request);
    assert!(
        names.contains(&"Edit") && names.contains(&"Write"),
        "{names:?}"
    );
    assert!(!names.contains(&"apply_patch"));
    // No level chosen: the table gives a first attempt its effort (decision L12-1).
    assert_eq!(request.effort, Some(Effort::Medium));
    assert!(!request.system.contains("apply_patch"));
}

// --- exit codes -------------------------------------------------------------------------------

#[tokio::test]
async fn stream_json_requires_verbose_like_claude() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![]);

    let outcome = sandbox
        .run(&["x", "--output-format", "stream-json"], &provider)
        .await;

    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.out, "");
    assert_eq!(outcome.err, fixture("stream_json_requires_verbose.stderr"));
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn argument_errors_exit_one_without_calling_the_model() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![]);
    let no_prompt: &[&str] = &[];
    let cases = [
        (no_prompt, "Input must be provided"),
        (
            &["x", "--resume", "unknown"][..],
            "No conversation found with session ID: unknown",
        ),
        (
            &["x", "--continue"][..],
            "No conversation found to continue",
        ),
        (&["x", "--session-id", "nope"][..], "Invalid session ID"),
        (
            &[
                "x",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ][..],
            "Input must be provided",
        ),
    ];
    for (args, message) in cases {
        let outcome = sandbox.run(args, &provider).await;
        assert_eq!(outcome.code, 1, "{args:?}");
        assert!(outcome.err.starts_with("Error: "), "{}", outcome.err);
        assert!(outcome.err.contains(message), "{args:?}: {}", outcome.err);
    }
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn a_provider_error_exits_one_with_an_error_result() {
    let cases = [
        (ErrorKind::Auth, json!(401)),
        (ErrorKind::UnauthorizedClient, json!(403)),
        (ErrorKind::RateLimited, json!(429)),
        (ErrorKind::Network, Value::Null),
    ];
    for (kind, status) in cases {
        let sandbox = Sandbox::new();
        let provider = Scripted::new(vec![failure(kind, "it broke")]);

        let outcome = sandbox
            .run(&["hi", "--output-format", "json"], &provider)
            .await;

        assert_eq!(outcome.code, 1, "{kind:?}");
        let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
        assert_eq!(result["is_error"], true);
        assert_eq!(result["subtype"], "error_during_execution");
        assert_eq!(result["errors"], json!(["it broke"]));
        assert_eq!(result["api_error_status"], status, "{kind:?}");
        assert!(result.get("result").is_none());
    }
}

#[tokio::test]
async fn a_provider_error_in_text_mode_goes_to_stderr() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![failure(ErrorKind::Auth, "log in again")]);

    let outcome = sandbox.run(&["hi"], &provider).await;

    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.out, "");
    assert_eq!(outcome.err, "Error: log in again\n");
}

#[tokio::test]
async fn a_provider_error_in_stream_json_ends_with_an_error_result() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![failure(ErrorKind::Server, "boom")]);

    let outcome = sandbox
        .run(
            &["hi", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 1);
    let types = outcome
        .lines()
        .iter()
        .map(|line| line["type"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(types, ["system", "result"]);
}

// --- argument parsing -------------------------------------------------------------------------

#[test]
fn tool_lists_accept_commas_spaces_and_the_kebab_alias() {
    let cli = Cli::try_parse_from([
        "tmrw",
        "-p",
        "--allowed-tools",
        "Read,Grep",
        "Bash(git log:*)",
        "--disallowedTools",
        "Edit",
        "--",
        "the prompt",
    ])
    .unwrap();
    assert_eq!(cli.allowed_tools, ["Read,Grep", "Bash(git log:*)"]);
    assert_eq!(cli.disallowed_tools, ["Edit"]);
    assert_eq!(cli.prompt.as_deref(), Some("the prompt"));
}

#[test]
fn every_claude_permission_mode_parses() {
    let modes = BTreeSet::from([
        "default",
        "acceptEdits",
        "auto",
        "bypassPermissions",
        "dontAsk",
        "manual",
        "plan",
    ]);
    for mode in &modes {
        Cli::try_parse_from(["tmrw", "-p", "x", "--permission-mode", mode]).unwrap();
    }
    assert!(Cli::try_parse_from(["tmrw", "-p", "x", "--permission-mode", "yolo"]).is_err());
}

// --- Subagents -------------------------------------------------------------------------------

fn task_call(id: &str, agent: &str, prompt: &str) -> Script {
    tool_reply(
        id,
        "Task",
        json!({
            "description": "look around",
            "prompt": prompt,
            "subagent_type": agent,
            "run_in_background": false,
        }),
    )
}

fn tool_names(request: &Request) -> Vec<&str> {
    request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

fn last_tool_result(request: &Request) -> String {
    match messages_of(request).last().unwrap().content.last().unwrap() {
        ContentBlock::ToolResult { content, .. } => content.text(),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_markdown_agent_runs_with_its_tools_and_model_under_the_policy_of_the_parent() {
    let sandbox = Sandbox::new();
    std::fs::create_dir_all(sandbox.work().join(".claude/agents")).unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews a change\ntools: Read, Bash\nmodel: haiku\n---\nYou review code.\n",
    )
    .unwrap();
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(vec![
        task_call("toolu_1", "reviewer", "review src"),
        tool_reply(
            "toolu_2",
            "Bash",
            json!({ "command": format!("touch {}", marker.display()) }),
        ),
        text_reply("Review: looks fine"),
        text_reply("The reviewer found nothing."),
    ]);

    let outcome = sandbox
        .run(&["review it", "--output-format", "json"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let result = &outcome.lines()[0];
    assert_eq!(result["result"], "The reviewer found nothing.");
    assert!(
        !marker.exists(),
        "the parent's policy refuses Bash in the subagent"
    );

    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    let parent = &requests[0];
    assert!(tool_names(parent).contains(&"Task"));
    let task = parent
        .tools
        .iter()
        .find(|tool| tool.name == "Task")
        .unwrap();
    for agent in [
        "general-purpose",
        "Explore",
        "Plan",
        "reviewer: Reviews a change",
    ] {
        assert!(task.description.contains(agent), "{agent}");
    }

    let child = &requests[1];
    assert_eq!(child.model, "claude-haiku-5-5", "the haiku alias");
    // The system prompt of the main conversation, so that its prefix is read from the cache; the
    // agent's prompt opens the conversation as its role.
    assert_eq!(child.system, parent.system);
    assert!(messages_of(child)[0].content.iter().any(|block| matches!(
        block,
        ContentBlock::Text { text, .. } if text.starts_with("<system-reminder>\n# role\nYou review code.")
    )));
    assert_eq!(tool_names(child), ["Read", "Bash"]);
    assert_eq!(child.messages.len(), 1, "a context of its own");
    assert!(last_tool_result(&requests[2]).starts_with("Permission denied:"));
    assert_eq!(requests[3].model, parent.model);
    assert_eq!(last_tool_result(&requests[3]), "Review: looks fine");

    let journal =
        tmrw_store::Journal::open(sandbox.dir.path().join("data").join("journal.db")).unwrap();
    let session = result["session_id"].as_str().unwrap();
    let children = journal.children(session).unwrap();
    assert_eq!(children.len(), 1);
    let messages = journal.messages(&children[0]).unwrap();
    assert_eq!(
        messages.len(),
        5,
        "context, prompt, Bash call, refusal, report"
    );
    assert_eq!(
        parsed(&messages[4]).content,
        [ContentBlock::text("Review: looks fine")]
    );
    assert_eq!(
        journal
            .latest_session(&sandbox.work().to_string_lossy())
            .unwrap()
            .as_deref(),
        Some(session),
        "--continue never resumes a subagent"
    );
}

#[tokio::test]
async fn the_agents_of_the_command_line_replace_those_of_the_project() {
    let sandbox = Sandbox::new();
    std::fs::create_dir_all(sandbox.work().join(".claude/agents")).unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/reviewer.md"),
        "---\nname: reviewer\ndescription: From the project\n---\nYou are the project's.\n",
    )
    .unwrap();
    std::fs::write(
        sandbox.work().join("agents.json"),
        r#"{"reviewer": {"description": "Reviews code", "prompt": "You are a code reviewer", "tools": ["Read"]}}"#,
    )
    .unwrap();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "reviewer", "review src"),
        text_reply("Review: fine"),
        text_reply("Done."),
    ]);

    let outcome = sandbox
        .run(&["review it", "--agents", "agents.json"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let task = requests[0]
        .tools
        .iter()
        .find(|tool| tool.name == "Task")
        .unwrap();
    assert!(task.description.contains("reviewer: Reviews code"));
    assert!(!task.description.contains("From the project"));
    assert_eq!(tool_names(&requests[1]), ["Read"]);
    assert!(
        messages_of(&requests[1])[0]
            .content
            .iter()
            .any(|block| matches!(
                block,
                ContentBlock::Text { text, .. } if text.contains("You are a code reviewer")
            ))
    );

    let provider = Scripted::new(vec![text_reply("Done.")]);
    let outcome = sandbox
        .run(
            &["go", "--agents", r#"{"x": {"description": "d"}}"#],
            &provider,
        )
        .await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(
        outcome
            .err
            .contains("Error parsing agent 'x' from JSON: prompt is required"),
        "{}",
        outcome.err
    );
}

#[tokio::test]
async fn the_main_conversation_runs_as_the_agent_of_dash_dash_agent() {
    let sandbox = Sandbox::new();
    std::fs::create_dir_all(sandbox.work().join(".claude/agents")).unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews\ntools: Read, Grep\nmodel: haiku\n---\nYou are the reviewer.\n",
    )
    .unwrap();
    let provider = Scripted::new(vec![text_reply("Done.")]);

    let outcome = sandbox
        .run(
            &[
                "review it",
                "--model",
                "claude-opus-5-5",
                "--agent",
                "reviewer",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let request = &provider.requests()[0];
    assert_eq!(request.model, "claude-opus-5-5", "--model wins");
    assert!(
        request.system.starts_with("You are the reviewer."),
        "{}",
        request.system
    );
    assert_eq!(tool_names(request), ["Read", "Grep"]);

    let provider = Scripted::new(vec![text_reply("Done.")]);
    sandbox
        .run(&["review it", "--agent", "reviewer"], &provider)
        .await;
    assert_eq!(provider.requests()[0].model, "claude-haiku-5-5");

    let provider = Scripted::new(vec![text_reply("Done.")]);
    let outcome = sandbox
        .run(&["review it", "--agent", "nobody"], &provider)
        .await;
    assert_ne!(outcome.code, 0);
    assert!(
        outcome
            .err
            .contains("--agent 'nobody' not found. Available agents: "),
        "{}",
        outcome.err
    );
}

#[tokio::test]
async fn an_agent_stops_at_its_max_turns_and_one_marked_background_never_waits() {
    let sandbox = Sandbox::new();
    std::fs::create_dir_all(sandbox.work().join(".claude/agents")).unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/brief.md"),
        "---\nname: brief\ndescription: One call\ntools: Read\nmaxTurns: 1\n---\nBe brief.\n",
    )
    .unwrap();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "brief", "read it"),
        tool_reply("toolu_2", "Read", json!({ "file_path": "/nowhere" })),
        text_reply("It stopped."),
    ]);

    let outcome = sandbox.run(&["go"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3, "one call of the agent, no second one");
    assert!(
        last_tool_result(&requests[2]).contains("Reached the maximum number of turns"),
        "{}",
        last_tool_result(&requests[2])
    );

    std::fs::write(
        sandbox.work().join(".claude/agents/brief.md"),
        "---\nname: brief\ndescription: Always behind\nbackground: true\n---\nBe brief.\n",
    )
    .unwrap();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "brief", "read it"),
        text_reply("Report."),
        text_reply("Launched."),
        text_reply("Done."),
    ]);

    let outcome = sandbox.run(&["go"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let launched = provider.requests().iter().any(|request| {
        messages_of(request).last().is_some_and(|message| {
            message.content.iter().any(|block| {
                matches!(
                    block,
                    ContentBlock::ToolResult { content, .. }
                        if content.text().starts_with("Async agent launched successfully.")
                )
            })
        })
    });
    assert!(launched, "run_in_background: false does not hold it");
}

#[tokio::test]
async fn a_deny_rule_on_an_agent_type_stops_that_agent_only() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "Explore", "find it"),
        task_call("toolu_2", "Plan", "plan it"),
        text_reply("Plan: nothing to do."),
        text_reply("Done."),
    ]);

    let outcome = sandbox
        .run(
            &[
                "go",
                "--output-format",
                "json",
                "--disallowedTools",
                "Agent(Explore)",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 4, "only the Plan agent called the model");
    let denied = last_tool_result(&requests[1]);
    assert!(denied.starts_with("Permission denied:"), "{denied}");
    assert!(denied.contains("Agent(Explore)"), "{denied}");
    let result = &outcome.lines()[0];
    assert_eq!(result["permission_denials"][0]["tool_name"], "Task");
    assert_eq!(result["permission_denials"].as_array().unwrap().len(), 1);
    assert_eq!(
        result["permission_denials"][0]["refusal"],
        json!({ "source": "rule", "rule": "Agent(Explore)" })
    );
    assert_eq!(last_tool_result(&requests[3]), "Plan: nothing to do.");
}

#[tokio::test]
async fn an_api_error_in_a_subagent_is_a_tool_error_and_the_run_exits_zero() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "general-purpose", "do it"),
        failure(ErrorKind::Overloaded, "overloaded_error"),
        text_reply("The agent failed."),
    ]);

    let outcome = sandbox
        .run(
            &["go", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let lines = outcome.lines();
    let result = lines.iter().find(|line| line["type"] == "user").unwrap();
    assert_eq!(result["message"]["content"][0]["is_error"], true);
    assert!(
        result["message"]["content"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("Agent terminated early due to an API error (Overloaded)")
    );
    assert_eq!(lines.last().unwrap()["result"], "The agent failed.");
}

// --- MCP ---------------------------------------------------------------------------------------

fn declare_http_server(sandbox: &Sandbox, url: &str) {
    std::fs::write(
        sandbox.work().join(".mcp.json"),
        json!({ "mcpServers": { "fake": { "type": "http", "url": format!("{url}/mcp") } } })
            .to_string(),
    )
    .unwrap();
}

fn tool_results(request: &Request) -> Vec<(String, bool)> {
    request
        .messages
        .iter()
        .flat_map(|message| message.message().content)
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.text(), is_error)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_agent_brings_its_own_server_which_only_it_sees() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    std::fs::create_dir_all(sandbox.work().join(".claude/agents")).unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/helper.md"),
        format!(
            "---\nname: helper\ndescription: Echoes\ntools: Read\nmcpServers:\n  - fake:\n      type: http\n      url: {}/mcp\n---\nYou echo.\n",
            server.url
        ),
    )
    .unwrap();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "helper", "echo hi"),
        tool_reply(
            "toolu_2",
            "ToolSearch",
            json!({ "query": "select:mcp__fake__echo" }),
        ),
        tool_reply("toolu_3", "mcp__fake__echo", json!({ "text": "hi" })),
        text_reply("echoed"),
        text_reply("Done."),
    ]);

    let outcome = sandbox
        .run(&["go", "--allowedTools", "mcp__fake__echo"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 5);
    assert!(!tool_names(&requests[0]).contains(&"mcp__fake__echo"));
    let names = tool_names(&requests[1]);
    assert_eq!(names[..2], ["Read", "ToolSearch"], "{names:?}");
    assert!(
        names[2..]
            .iter()
            .all(|name| name.starts_with("mcp__fake__"))
            && names.contains(&"mcp__fake__echo"),
        "its tools list need not name its own server: {names:?}"
    );
    assert_eq!(
        tool_results(&requests[3]).last().unwrap(),
        &("echo: hi".to_string(), false)
    );
    assert!(!tool_names(&requests[4]).contains(&"mcp__fake__echo"));
}

#[tokio::test]
async fn fifty_mcp_tools_leave_the_prefix_alone_and_are_found_with_tool_search() {
    let server = support::HttpServer::start(44).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let provider = Scripted::new(vec![
        tool_reply(
            "toolu_1",
            "ToolSearch",
            json!({ "query": "select:mcp__fake__echo" }),
        ),
        tool_reply("toolu_2", "mcp__fake__echo", json!({ "text": "hi" })),
        text_reply("done"),
    ]);

    let outcome = sandbox
        .run(&["go", "--allowedTools", "mcp__fake__echo"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);

    // The request lists the tools that are not deferred, ToolSearch among them, and the deferred
    // ones by name, all marked `defer_loading`: the built-in deferred tools, among them the two
    // resource tools of a server that has resources, then the 50 MCP tools.
    let (open, deferred): (Vec<_>, Vec<_>) = requests[0]
        .tools
        .iter()
        .partition(|tool| !tool.defer_loading);
    assert!(open.iter().any(|tool| tool.name == "ToolSearch"));
    let names = deferred
        .iter()
        .map(|tool| tool.name.as_str())
        .collect::<Vec<_>>();
    let built_in = names
        .iter()
        .take_while(|name| !name.starts_with("mcp__"))
        .copied()
        .collect::<Vec<_>>();
    for name in [
        "ListMcpResourcesTool",
        "Monitor",
        "ReadMcpResourceTool",
        "TaskCreate",
        "TaskGet",
        "TaskList",
        "TaskUpdate",
    ] {
        assert!(built_in.contains(&name), "{built_in:?}");
    }
    let mcp = &names[built_in.len()..];
    assert_eq!(mcp.len(), 50);
    assert!(mcp.iter().all(|name| name.starts_with("mcp__fake__")));

    // Loading a tool changes neither the tools, nor the system prompt, nor the earlier messages:
    // what the provider caches is byte for byte the same on every turn.
    let bytes = |request: &Request| {
        (
            serde_json::to_string(&request.tools).unwrap(),
            request.system.clone(),
        )
    };
    assert_eq!(bytes(&requests[0]), bytes(&requests[1]));
    assert_eq!(bytes(&requests[1]), bytes(&requests[2]));
    assert!(
        requests[0]
            .system
            .contains("MCP servers are declared: fake.")
    );
    assert!(!requests[0].system.contains("filler_"));
    for pair in requests.windows(2) {
        let (before, after) = (&pair[0].messages, &pair[1].messages);
        assert!(
            after.len() >= before.len()
                && before.iter().zip(after.iter()).all(|(earlier, later)| {
                    earlier.role() == later.role() && earlier.content_json() == later.content_json()
                }),
            "the history is append-only"
        );
    }

    // ToolSearch answers with a reference, which the API expands into the schema.
    let found = requests[2]
        .messages
        .iter()
        .flat_map(|message| message.message().content)
        .find_map(|block| match block {
            ContentBlock::ToolResult { content, .. } => {
                Some(serde_json::to_value(content).unwrap())
            }
            _ => None,
        });
    assert_eq!(
        found,
        Some(json!([{ "type": "tool_reference", "tool_name": "mcp__fake__echo" }]))
    );
    assert_eq!(
        tool_results(&requests[2])[1],
        ("echo: hi".to_string(), false)
    );
}

#[tokio::test]
async fn the_resources_of_a_server_are_listed_and_read_without_asking() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let provider = Scripted::new(vec![
        tool_reply(
            "toolu_1",
            "ToolSearch",
            json!({ "query": "select:ListMcpResourcesTool,ReadMcpResourceTool" }),
        ),
        tool_reply("toolu_2", "ListMcpResourcesTool", json!({})),
        tool_reply(
            "toolu_3",
            "ReadMcpResourceTool",
            json!({ "server": "fake", "uri": "fake://notes" }),
        ),
        text_reply("done"),
    ]);

    let outcome = sandbox.run(&["go"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert!(!tool_names(&requests[0]).contains(&"WaitForMcpServers"));
    let results = tool_results(&requests[3]);
    assert!(
        results[1]
            .0
            .starts_with(r#"[{"uri":"fake://notes","name":"notes""#),
        "{:?}",
        results[1]
    );
    assert_eq!(
        results[2],
        (
            r#"{"contents":[{"uri":"fake://notes","mimeType":"text/plain","text":"the notes"}]}"#
                .to_string(),
            false
        )
    );
}

#[tokio::test]
async fn subagents_inherit_the_deferred_mcp_tools_unless_their_tools_leave_them_out() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    std::fs::create_dir_all(sandbox.work().join(".claude/agents")).unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/reader.md"),
        "---\nname: reader\ndescription: Reads\ntools: Read\n---\nYou read.\n",
    )
    .unwrap();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "general-purpose", "use the server"),
        tool_reply(
            "toolu_2",
            "ToolSearch",
            json!({ "query": "select:mcp__fake__echo" }),
        ),
        tool_reply("toolu_3", "mcp__fake__echo", json!({ "text": "hi" })),
        text_reply("echoed"),
        task_call("toolu_4", "reader", "just read"),
        text_reply("read"),
        text_reply("done"),
    ]);

    let outcome = sandbox
        .run(&["go", "--allowedTools", "mcp__fake"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let inherited = tool_names(&requests[1]);
    assert!(inherited.contains(&"ToolSearch"), "{inherited:?}");
    assert!(
        requests[1]
            .tools
            .iter()
            .any(|tool| tool.defer_loading && tool.name == "mcp__fake__echo")
    );
    assert_eq!(last_tool_result(&requests[3]), "echo: hi");
    assert_eq!(tool_names(&requests[5]), ["Read"]);
}

#[tokio::test]
async fn the_deferred_tools_are_named_once_after_the_prompt_as_in_claude_code() {
    let server = support::HttpServer::start(20).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "Bash", json!({ "command": "true" })),
        text_reply("done"),
    ]);

    let outcome = sandbox
        .run(
            &[
                "go",
                "--disallowedTools",
                "mcp__fake__echo",
                "--permission-mode",
                "bypassPermissions",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let notices = deferred_notices(&requests[0]);
    assert_eq!(notices.len(), 1, "{notices:?}");
    let notice = notices[0]
        .strip_prefix("<system-reminder>\n")
        .and_then(|text| text.strip_suffix("\n</system-reminder>"))
        .unwrap();
    // The reminders of a prompt share one block: the unattended note of `-p` comes first.
    let notice = &notice[notice.find("The following deferred tools").unwrap()..];
    let (lead, names) = notice.split_once('\n').unwrap();
    assert_eq!(
        lead,
        "The following deferred tools are now available via ToolSearch. Their schemas are NOT \
         loaded \u{2014} calling them directly will fail with InputValidationError. Use ToolSearch \
         with query \"select:<name>[,<name>...]\" to load tool schemas before calling them:"
    );
    let names = names.lines().collect::<Vec<_>>();
    assert!(names.contains(&"mcp__fake__filler_19"), "{names:?}");
    assert!(
        !names.contains(&"mcp__fake__echo"),
        "a withheld tool is not named"
    );
    // None of the 20 tools; past 30 a server is told as one row is in the prefix: they go marked `defer_loading`.
    assert!(
        requests[0]
            .tools
            .iter()
            .filter(|tool| tool.name.starts_with("mcp__"))
            .all(|tool| tool.defer_loading)
    );
    // Told once: the request after the call names nothing new.
    assert_eq!(deferred_notices(&requests[1]).len(), 1);
}

/// The texts of `request` that name the deferred tools.
fn deferred_notices(request: &Request) -> Vec<String> {
    messages_of(request)
        .into_iter()
        .flat_map(|message| message.content)
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } if text.contains(DEFERRED_NOTICE) => Some(text),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_mcp_tool_goes_through_the_policy_like_any_other() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let script = || {
        Scripted::new(vec![
            tool_reply("toolu_1", "mcp__fake__echo", json!({ "text": "hi" })),
            text_reply("done"),
        ])
    };

    let refused = script();
    let outcome = sandbox
        .run(&["go", "--output-format", "json"], &refused)
        .await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let (content, is_error) = tool_results(&refused.requests()[1]).remove(0);
    assert!(
        is_error && content.starts_with("Permission denied:"),
        "{content}"
    );
    let result = &outcome.lines()[0];
    assert_eq!(
        result["permission_denials"][0]["tool_name"],
        "mcp__fake__echo"
    );

    let denied = script();
    let outcome = sandbox
        .run(
            &[
                "go",
                "--allowedTools",
                "mcp__fake",
                "--disallowedTools",
                "mcp__fake__echo",
            ],
            &denied,
        )
        .await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(tool_results(&denied.requests()[1])[0].1);

    let allowed = script();
    sandbox
        .run(&["go", "--allowedTools", "mcp__fake"], &allowed)
        .await;
    assert_eq!(
        tool_results(&allowed.requests()[1])[0],
        ("echo: hi".to_string(), false)
    );
}

#[tokio::test]
async fn without_mcp_servers_only_the_built_in_deferred_tools_are_deferred() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);

    let strict = Scripted::new(vec![text_reply("ok")]);
    sandbox.run(&["go", "--strict-mcp-config"], &strict).await;
    let deferred = strict.requests()[0]
        .tools
        .iter()
        .filter(|tool| tool.defer_loading)
        .map(|tool| tool.name.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        deferred,
        [
            "ListAgents",
            "Artifact",
            "EnterWorktree",
            "ExitWorktree",
            "Monitor",
            "PushNotification",
            "ReportFindings",
            "TaskCreate",
            "TaskGet",
            "TaskList",
            "TaskUpdate",
            "TeamCreate",
            "TeamDelete",
            "Workflow"
        ]
    );
    assert!(tool_names(&strict.requests()[0]).contains(&"ToolSearch"));
    assert!(!strict.requests()[0].system.contains("MCP"));

    let configured = Scripted::new(vec![text_reply("ok")]);
    sandbox.run(&["go"], &configured).await;
    assert!(tool_names(&configured.requests()[0]).contains(&"ToolSearch"));
}

#[tokio::test]
async fn a_server_that_fails_is_reported_and_the_run_goes_on() {
    let sandbox = Sandbox::new();
    std::fs::write(
        sandbox.work().join(".mcp.json"),
        json!({ "mcpServers": { "ghost": { "command": "/nonexistent/tmrw-server" } } }).to_string(),
    )
    .unwrap();
    let provider = Scripted::new(vec![text_reply("ok")]);

    let outcome = sandbox.run(&["go"], &provider).await;

    assert_eq!(outcome.code, 0);
    assert!(
        outcome
            .err
            .contains("Warning: MCP server ghost failed to connect"),
        "{}",
        outcome.err
    );
    assert!(
        !tool_names(&provider.requests()[0])
            .iter()
            .any(|name| name.starts_with("mcp__"))
    );
}

#[tokio::test]
async fn an_unreadable_mcp_config_exits_one_before_calling_the_model() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("ok")]);

    let outcome = sandbox
        .run(&["go", "--mcp-config", "/nonexistent/mcp.json"], &provider)
        .await;

    assert_eq!(outcome.code, 1);
    assert!(
        outcome.err.starts_with("Error: Invalid MCP configuration"),
        "{}",
        outcome.err
    );
    assert!(provider.requests().is_empty());
}

// --- WebSearch, Skill, NotebookEdit, background commands -----------------------------------------

fn search_blocks() -> Vec<ContentBlock> {
    vec![
        ContentBlock::text("Je cherche."),
        ContentBlock::ServerToolUse {
            id: "srvtoolu_1".into(),
            name: "web_search".into(),
            input: json!({ "query": "habitants Paris" }),
        },
        ContentBlock::WebSearchToolResult {
            tool_use_id: "srvtoolu_1".into(),
            content: json!([{
                "type": "web_search_result",
                "url": "https://example.test/paris",
                "title": "Paris",
                "encrypted_content": "EqgfCioIARgB",
                "page_age": null
            }]),
        },
        ContentBlock::text("Environ 2,1 millions."),
    ]
}

fn searched(stop_reason: StopReason, content: Vec<ContentBlock>) -> Script {
    vec![Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content,
        },
        usage: Usage {
            web_search_requests: 1,
            ..usage(10, 4)
        },
        stop_reason,
    })]
}

#[tokio::test]
async fn web_search_is_a_server_tool_only_when_the_policy_lets_it_run() {
    let sandbox = Sandbox::new();
    for (args, sent) in [
        (vec!["go"], false),
        (vec!["go", "--allowedTools", "WebSearch"], true),
        (vec!["go", "--permission-mode", "bypassPermissions"], true),
        (
            vec![
                "go",
                "--permission-mode",
                "bypassPermissions",
                "--disallowedTools",
                "WebSearch",
            ],
            false,
        ),
    ] {
        let provider = Scripted::new(vec![text_reply("ok")]);
        assert_eq!(sandbox.run(&args, &provider).await.code, 0);
        let request = &provider.requests()[0];
        let names = tool_names(request);
        assert_eq!(names.contains(&"WebSearch"), sent, "{args:?}");
        if sent {
            let search = request
                .tools
                .iter()
                .find(|t| t.name == "WebSearch")
                .unwrap();
            assert!(search.is_server());
            assert_eq!(search.wire()["type"], "web_search_20250305");
            assert_eq!(search.wire()["name"], "web_search");
            // Before the tools that carry the cache breakpoint, so that nothing moves.
            let at = |name: &str| names.iter().position(|known| *known == name);
            assert!(at("WebSearch") < at("Task") && at("Task") < at("ToolSearch"));
        }
    }
}

#[tokio::test]
async fn web_search_blocks_are_kept_resent_unchanged_and_counted() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![
        searched(StopReason::PauseTurn, search_blocks()[..3].to_vec()),
        searched(StopReason::EndTurn, search_blocks()[3..].to_vec()),
    ]);

    let outcome = sandbox
        .run(
            &[
                "combien d'habitants à Paris",
                "--allowedTools",
                "WebSearch",
                "--model",
                "claude-haiku-4-5",
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    // `pause_turn` resumes with the history as it is: the assistant message comes back unchanged.
    assert_eq!(requests.len(), 2);
    let resumed = requests[1].messages.last().unwrap().message();
    assert_eq!(resumed.role, Role::Assistant);
    assert_eq!(resumed.content, search_blocks()[..3].to_vec());

    let result = &outcome.lines()[0];
    assert_eq!(result["result"], "Environ 2,1 millions.");
    assert_eq!(result["usage"]["server_tool_use"]["web_search_requests"], 2);
    assert_eq!(
        result["modelUsage"]["claude-haiku-4-5"]["webSearchRequests"],
        2
    );
    // Two searches at $0.01 each on top of the tokens.
    assert!(result["total_cost_usd"].as_f64().unwrap() > 0.02);
}

#[tokio::test]
async fn skills_are_listed_in_the_tool_and_loaded_by_name_under_the_test_home() {
    let sandbox = Sandbox::new();
    let skill = sandbox.dir.path().join("home/.claude/skills/release");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: release\ndescription: Cuts a release\n---\nRun the checklist for $ARGUMENTS.\n",
    )
    .unwrap();
    let provider = Scripted::new(vec![
        tool_reply(
            "toolu_1",
            "Skill",
            json!({ "skill": "release", "args": "1.2" }),
        ),
        text_reply("done"),
    ]);

    let outcome = sandbox.run(&["go"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let spec = requests[0]
        .tools
        .iter()
        .find(|t| t.name == "Skill")
        .unwrap();
    assert!(spec.description.contains("release: Cuts a release"));
    let loaded = last_tool_result(&requests[1]);
    assert!(loaded.contains("Run the checklist for 1.2."), "{loaded}");

    // No skill: the tool all the same, as in Claude Code, its description alone.
    let empty = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("ok")]);
    empty.run(&["go"], &provider).await;
    let requests = provider.requests();
    let spec = requests[0]
        .tools
        .iter()
        .find(|t| t.name == "Skill")
        .unwrap();
    assert!(spec.description.starts_with("Invoke a skill."));
    assert!(
        !spec
            .description
            .contains("The following skills are available")
    );
}

#[tokio::test]
async fn a_skill_in_context_fork_runs_in_its_agent_and_gives_its_report() {
    let sandbox = Sandbox::new();
    let skill = sandbox.dir.path().join("home/.claude/skills/survey");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: survey\ndescription: Surveys the code\ncontext: fork\nagent: Explore\n\
         model: opus\neffort: low\n---\nSurvey $ARGUMENTS.\n",
    )
    .unwrap();
    let provider = Scripted::new(vec![
        tool_reply(
            "toolu_1",
            "Skill",
            json!({ "skill": "survey", "args": "src" }),
        ),
        text_reply("Three modules."),
        text_reply("done"),
    ]);

    let outcome = sandbox.run(&["go"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    let child = &requests[1];
    assert!(
        prompt_text(child).contains("\n\nSurvey src."),
        "{}",
        prompt_text(child)
    );
    assert!(
        !tool_names(child).contains(&"Edit"),
        "Explore, read-only: {:?}",
        tool_names(child)
    );
    // The skill's model and effort run its agent, as a call of `Task` naming them would.
    assert_eq!(child.model, "claude-opus-5-5");
    assert_eq!(child.effort, Some(Effort::Low));
    assert_ne!(
        requests[2].model, "claude-opus-5-5",
        "the conversation keeps its own"
    );
    assert_eq!(
        last_tool_result(&requests[2]),
        "Skill \"survey\" completed (forked execution).\nResult:\nThree modules."
    );
}

/// A skill of `context: fork` in the user's skills, read-only and steered, like `survey`.
fn survey_skill(sandbox: &Sandbox) {
    let skill = sandbox.dir.path().join("home/.claude/skills/survey");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: survey\ndescription: Surveys the code\ncontext: fork\nagent: Explore\n\
         model: opus\neffort: low\n---\nSurvey $ARGUMENTS.\n",
    )
    .unwrap();
}

#[tokio::test]
async fn a_typed_skill_in_context_fork_answers_with_the_report_of_its_agent() {
    let sandbox = Sandbox::new();
    survey_skill(&sandbox);
    let provider = Scripted::new(vec![text_reply("Three modules.")]);

    let outcome = sandbox.run(&["/survey src"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    // The agent alone was asked, with the skill's model and effort; the conversation was not.
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    let child = &requests[0];
    assert!(
        prompt_text(child).contains("\n\nSurvey src."),
        "{}",
        prompt_text(child)
    );
    assert!(!tool_names(child).contains(&"Edit"), "Explore, read-only");
    assert_eq!(child.model, "claude-opus-5-5");
    assert_eq!(child.effort, Some(Effort::Low));
    assert_eq!(outcome.out, "Three modules.\n");
}

#[tokio::test]
async fn the_model_reads_a_typed_forked_skill_and_its_report_with_the_next_prompt() {
    let sandbox = Sandbox::new();
    survey_skill(&sandbox);
    let stdin = format!(
        "{}{}",
        user_line(json!("/survey src")),
        user_line(json!("and so?"))
    );
    let provider = Scripted::new(vec![text_reply("Three modules."), text_reply("Fine.")]);

    let outcome = sandbox
        .run_with_stdin(
            &[
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            Some(&stdin),
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let texts: Vec<String> = messages_of(&requests[1])
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } if !text.starts_with("<system-reminder>") => {
                Some(text.clone())
            }
            _ => None,
        })
        .collect();
    let at = texts
        .iter()
        .position(|text| text == "/survey src")
        .expect("the typed command");
    assert_eq!(
        texts[at + 1..],
        [
            "<local-command-stdout>Three modules.</local-command-stdout>".to_owned(),
            "and so?".to_owned()
        ]
    );
    let results: Vec<Value> = outcome
        .lines()
        .into_iter()
        .filter(|line| line["type"] == "result")
        .collect();
    assert_eq!(results[0]["result"], "Three modules.");
    assert_eq!(results[1]["result"], "Fine.");
}

#[tokio::test]
async fn a_skill_a_subagent_loads_steers_the_rest_of_its_turn() {
    let sandbox = Sandbox::new();
    let skill = sandbox.dir.path().join("home/.claude/skills/quick");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: quick\ndescription: Answers fast\nmodel: opus\neffort: low\n---\nBe brief.\n",
    )
    .unwrap();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "general-purpose", "look"),
        tool_reply("toolu_2", "Skill", json!({ "skill": "quick" })),
        text_reply("Looked."),
        text_reply("done"),
    ]);

    let outcome = sandbox.run(&["go"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 4);
    let (before, after) = (&requests[1], &requests[2]);
    assert_ne!(before.model, "claude-opus-5-5");
    assert_eq!(after.model, "claude-opus-5-5");
    assert_eq!(after.effort, Some(Effort::Low));
    // The main conversation is not steered by its subagent's skill.
    assert_eq!(requests[3].model, requests[0].model);
    assert_eq!(requests[3].effort, requests[0].effort);
}

#[tokio::test]
async fn a_denied_skill_tool_is_not_sent() {
    let sandbox = Sandbox::new();
    let skill = sandbox.dir.path().join("home/.claude/skills/release");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\ndescription: x\n---\nbody\n").unwrap();
    let provider = Scripted::new(vec![text_reply("ok")]);

    sandbox
        .run(&["go", "--disallowedTools", "Skill"], &provider)
        .await;

    assert!(!tool_names(&provider.requests()[0]).contains(&"Skill"));
}

/// The last text block of `request` but the names of the deferred tools: the prompt of a first
/// request, after the reminders that come before it.
fn prompt_text(request: &Request) -> String {
    messages_of(request)
        .last()
        .unwrap()
        .content
        .iter()
        .rev()
        .find_map(|block| match block {
            ContentBlock::Text { text, .. } if !text.contains(DEFERRED_NOTICE) => {
                Some(text.clone())
            }
            _ => None,
        })
        .unwrap()
}

/// A user skill that greets with a granted `!` command, one that runs an ungranted one, one the
/// model alone may load, and a project command in a namespace.
fn skills_and_commands(sandbox: &Sandbox) {
    let write = |path: &Path, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let home = sandbox.dir.path().join("home/.claude");
    write(
        &home.join("skills/greet/SKILL.md"),
        "---\ndescription: Greets\narguments: [who]\nallowed-tools: Bash(echo:*)\n---\n\
         Hello $who, !`echo from-the-shell`.\n",
    );
    write(
        &home.join("skills/touchy/SKILL.md"),
        "---\ndescription: Touches\n---\nMade: !`touch made`\n",
    );
    write(
        &home.join("skills/inner/SKILL.md"),
        "---\ndescription: Inner\nuser-invocable: false\n---\nModel only.\n",
    );
    write(
        &sandbox.work().join(".claude/commands/ops/status.md"),
        "Report the status.\n",
    );
}

#[tokio::test]
async fn a_prompt_that_names_a_skill_loads_it_and_init_lists_skills_and_commands() {
    let sandbox = Sandbox::new();
    skills_and_commands(&sandbox);
    let provider = Scripted::new(vec![text_reply("hi"), text_reply("ok")]);

    let greet = sandbox
        .run(
            &["/greet Bob", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;
    let command = sandbox.run(&["/ops:status now"], &provider).await;

    assert_eq!(greet.code, 0, "{}", greet.err);
    let init = &greet.lines()[0];
    assert_eq!(init["skills"], json!(["greet", "touchy"]));
    assert_eq!(
        init["slash_commands"],
        json!(["greet", "ops:status", "touchy"])
    );
    let requests = provider.requests();
    let skill_dir = sandbox.dir.path().join("home/.claude/skills/greet");
    assert_eq!(
        prompt_text(&requests[0]),
        format!(
            "<command-message>greet</command-message>\n<command-name>/greet</command-name>\n\
             <command-args>Bob</command-args>\nBase directory for this skill: {}\n\n\
             Hello Bob, from-the-shell.\n",
            skill_dir.display()
        )
    );
    assert_eq!(command.code, 0, "{}", command.err);
    assert_eq!(
        prompt_text(&requests[1]),
        "<command-message>ops:status</command-message>\n<command-name>/ops:status</command-name>\n\
         <command-args>now</command-args>\nReport the status.\n\n\nARGUMENTS: now"
    );
}

#[tokio::test]
async fn a_typed_skill_grants_its_allowed_tools_for_the_turn_it_opens() {
    let sandbox = Sandbox::new();
    let skill = sandbox.work().join(".claude/skills/make/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\ndescription: Makes\nallowed-tools: Bash(touch:*)\n---\nMake the marker.\n",
    )
    .unwrap();
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(touch_script(&marker));

    let outcome = sandbox.run(&["/make"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(
        marker.exists(),
        "the skill allowed the command for its turn"
    );
}

#[tokio::test]
async fn a_loaded_skill_allows_denies_and_picks_the_model_for_the_rest_of_the_turn() {
    let sandbox = Sandbox::new();
    let skill = sandbox.work().join(".claude/skills/make/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\ndescription: Makes\nallowed-tools: Bash(touch:*)\ndisallowed-tools: Read\n\
         model: haiku\n---\nMake the marker.\n",
    )
    .unwrap();
    let marker = sandbox.work().join("created.txt");
    let read = sandbox.work().join("notes.txt");
    std::fs::write(&read, "notes").unwrap();
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "Skill", json!({ "skill": "make" })),
        tool_reply(
            "toolu_2",
            "Bash",
            json!({ "command": format!("touch {}", marker.display()) }),
        ),
        tool_reply(
            "toolu_3",
            "Read",
            json!({ "file_path": read.display().to_string() }),
        ),
        text_reply("done"),
    ]);

    let outcome = sandbox
        .run(
            &[
                "make it",
                "--model",
                "claude-opus-5-5",
                "--allowedTools",
                "Skill(make)",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(marker.exists(), "the skill allowed the command");
    let requests = provider.requests();
    let models = requests
        .iter()
        .map(|request| request.model.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        models,
        [
            "claude-opus-5-5",
            "claude-haiku-5-5",
            "claude-haiku-5-5",
            "claude-haiku-5-5"
        ]
    );
    let lines = outcome.claude_lines();
    let denied = lines
        .iter()
        .flat_map(|line| {
            line["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .find(|block| block["tool_use_id"] == "toolu_3")
        .unwrap();
    assert_eq!(denied["is_error"], true);
    assert!(
        denied["content"]
            .to_string()
            .contains("the skill invoked in this turn"),
        "{denied}"
    );
}

#[tokio::test]
async fn a_read_only_command_of_a_skill_runs_without_allowed_tools_as_in_claude_code() {
    let sandbox = Sandbox::new();
    let skill = sandbox
        .dir
        .path()
        .join("home/.claude/skills/where/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(&skill, "---\ndescription: Where\n---\nFiles: !`ls`\n").unwrap();
    std::fs::write(sandbox.work().join("listed.txt"), "").unwrap();
    let provider = Scripted::new(vec![text_reply("ok")]);

    let outcome = sandbox.run(&["/where"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert!(
        prompt_text(&requests[0]).contains("listed.txt"),
        "{}",
        outcome.out
    );
}

#[tokio::test]
async fn a_command_the_user_may_not_run_or_that_fails_answers_without_the_model() {
    let sandbox = Sandbox::new();
    skills_and_commands(&sandbox);
    let provider = Scripted::new(vec![text_reply("unused")]);

    let inner = sandbox
        .run(&["/inner", "--output-format", "json"], &provider)
        .await;
    let touchy = sandbox.run(&["/touchy"], &provider).await;

    assert_eq!(inner.code, 0, "{}", inner.err);
    let result: Value = serde_json::from_str(&inner.out).unwrap();
    assert_eq!(
        result["result"],
        "This skill can only be invoked by Claude, not directly by users. Ask Claude to use the \
         \"inner\" skill for you."
    );
    assert_eq!(result["num_turns"], 0);
    assert_eq!(touchy.code, 0, "{}", touchy.err);
    assert!(
        touchy
            .out
            .starts_with("Shell command permission check failed for pattern \"!`touch made`\": "),
        "{}",
        touchy.out
    );
    assert!(!sandbox.work().join("made").exists());
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn an_unknown_command_reaches_the_model_after_a_reminder_unless_commands_are_off() {
    let sandbox = Sandbox::new();
    skills_and_commands(&sandbox);
    let provider = Scripted::new(vec![text_reply("ok"), text_reply("ok")]);

    sandbox.run(&["/nope do it"], &provider).await;
    let off = sandbox
        .run(
            &[
                "/greet Bob",
                "--disable-slash-commands",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            &provider,
        )
        .await;

    let requests = provider.requests();
    let unknown = prompt_text(&requests[0]);
    assert!(
        unknown.starts_with(
            "<system-reminder>\nThe user's message starts with the slash command /nope, but no \
             command with that name is available in this session, so it did not run. Slash \
             commands available in this session: /greet, /ops:status, /touchy. Treat"
        ),
        "{unknown}"
    );
    assert!(
        unknown.ends_with("</system-reminder>\n/nope do it"),
        "{unknown}"
    );
    assert_eq!(prompt_text(&requests[1]), "/greet Bob");
    assert!(!tool_names(&requests[1]).contains(&"Skill"));
    assert_eq!(off.lines()[0]["skills"], json!([]));
}

#[tokio::test]
async fn a_skill_that_grants_tools_needs_approval_before_the_model_loads_it() {
    let sandbox = Sandbox::new();
    skills_and_commands(&sandbox);
    let call = || {
        tool_reply(
            "toolu_1",
            "Skill",
            json!({ "skill": "greet", "args": "Ann" }),
        )
    };
    let provider = Scripted::new(vec![call(), text_reply("no"), call(), text_reply("yes")]);

    let refused = sandbox
        .run(&["go", "--output-format", "json"], &provider)
        .await;
    let allowed = sandbox
        .run(&["go", "--allowedTools", "Skill(greet)"], &provider)
        .await;

    assert_eq!(refused.code, 0, "{}", refused.err);
    let result: Value = serde_json::from_str(&refused.out).unwrap();
    assert_eq!(result["permission_denials"][0]["tool_name"], "Skill");
    let requests = provider.requests();
    let denied = last_tool_result(&requests[1]);
    assert!(denied.contains("Execute skill: greet."), "{denied}");
    assert_eq!(allowed.code, 0, "{}", allowed.err);
    let loaded = last_tool_result(&requests[3]);
    assert!(
        loaded.starts_with("Launching skill: greet\nBase directory for this skill: "),
        "{loaded}"
    );
    assert!(loaded.ends_with("Hello Ann, from-the-shell.\n"), "{loaded}");
}

#[tokio::test]
async fn notebook_edit_changes_one_cell_and_keeps_the_prefix() {
    let sandbox = Sandbox::new();
    let path = sandbox.work().join("n.ipynb");
    std::fs::write(
        &path,
        json!({
            "cells": [{ "cell_type": "code", "metadata": {}, "source": ["print(1)"],
                        "outputs": [], "execution_count": null }],
            "metadata": {}, "nbformat": 4, "nbformat_minor": 4
        })
        .to_string(),
    )
    .unwrap();
    let path_text = path.to_string_lossy().into_owned();
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "Read", json!({ "file_path": path_text })),
        tool_reply(
            "toolu_2",
            "NotebookEdit",
            json!({ "notebook_path": path_text, "cell_id": "cell-0", "new_source": "print(2)" }),
        ),
        text_reply("done"),
    ]);

    let outcome = sandbox
        .run(
            &[
                "go",
                "--permission-mode",
                "acceptEdits",
                "--allowedTools",
                "Read",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let notebook: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(notebook["cells"][0]["source"], json!(["print(2)"]));
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(tool_names(&requests[0]), tool_names(&requests[2]));
    let skill_tool = |request: &Request| {
        request
            .tools
            .iter()
            .find(|tool| tool.name == "Skill")
            .map(|tool| tool.description.clone())
    };
    assert_eq!(skill_tool(&requests[0]), skill_tool(&requests[2]));
}

#[tokio::test]
async fn a_background_command_is_waited_for_and_notified_like_claude() {
    let sandbox = Sandbox::new();
    let marker = sandbox.work().join("finished");
    let provider = Scripted::new(vec![
        tool_reply(
            "toolu_1",
            "Bash",
            json!({ "command": "echo started; sleep 0.3; touch finished", "run_in_background": true }),
        ),
        text_reply("It runs."),
        text_reply("done"),
    ]);

    let outcome = sandbox
        .run(&["go", "--permission-mode", "bypassPermissions"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(outcome.out, "done\n");
    assert!(marker.exists(), "the run waited for the command");
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    let started = last_tool_result(&requests[1]);
    assert!(
        started.contains("running in background with ID: b1"),
        "{started}"
    );
    let notified = requests[2].messages.last().unwrap().content_json();
    assert!(notified.contains("<task-notification>"), "{notified}");
    assert!(notified.contains("<task-id>b1</task-id>"), "{notified}");
    assert!(
        notified.contains("<status>completed</status>"),
        "{notified}"
    );
}

// --- stream-json input as the turns go, replay, partial messages ------------------------------

const STREAM_IO: [&str; 5] = [
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
];

/// A client that gives its second message only once the model has been called: a read before
/// that waits, as on a pipe the client has not written to yet.
struct TurnByTurn {
    provider: Arc<Scripted>,
    lines: VecDeque<String>,
    pending: VecDeque<u8>,
}

impl tokio::io::AsyncRead for TurnByTurn {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if self.pending.is_empty() {
            let second = self.lines.len() == 1;
            if second && self.provider.requests().is_empty() {
                context.waker().wake_by_ref();
                return std::task::Poll::Pending;
            }
            if let Some(line) = self.lines.pop_front() {
                self.pending.extend(line.into_bytes());
            }
        }
        let n = buf.remaining().min(self.pending.len());
        let bytes = self.pending.drain(..n).collect::<Vec<_>>();
        buf.put_slice(&bytes);
        std::task::Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn a_stream_json_message_written_during_a_turn_is_the_next_turn() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("first"), text_reply("second")]);
    let stdin = TurnByTurn {
        provider: provider.clone(),
        lines: VecDeque::from([user_line(json!("one")), user_line(json!("two"))]),
        pending: VecDeque::new(),
    };

    let outcome = sandbox
        .run_piped(&STREAM_IO, Some(Stdin::new(stdin)), &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(provider.requests().len(), 2);
    let results = outcome
        .lines()
        .into_iter()
        .filter(|line| line["type"] == "result")
        .map(|line| line["result"].clone())
        .collect::<Vec<_>>();
    assert_eq!(results, [json!("first"), json!("second")]);
}

#[tokio::test]
async fn a_stream_json_line_tmrw_cannot_take_after_a_turn_ends_the_run() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("first")]);
    let stdin = format!(
        "{}{}\n",
        user_line(json!("one")),
        json!({ "type": "assistant", "message": { "content": "x" } })
    );

    let outcome = sandbox
        .run_with_stdin(&STREAM_IO, Some(&stdin), &provider)
        .await;

    assert_eq!(outcome.code, 1);
    assert_eq!(provider.requests().len(), 1);
    assert!(
        outcome
            .err
            .contains("line 2: only messages of type \"user\""),
        "{}",
        outcome.err
    );
}

#[tokio::test]
async fn replay_prints_each_user_message_back_before_its_turn() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("first"), text_reply("second")]);
    let stdin = format!(
        "{}\n{}\n",
        json!({
            "type": "user",
            "message": { "role": "user", "content": "one" },
            "uuid": "11111111-2222-3333-4444-555555555555",
        }),
        user_line(json!("two")).trim_end()
    );
    let mut args = STREAM_IO.to_vec();
    args.push("--replay-user-messages");

    let outcome = sandbox.run_with_stdin(&args, Some(&stdin), &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let lines = outcome.claude_lines();
    let kinds = lines
        .iter()
        .map(|line| line["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "system",
            "command_lifecycle",
            "user",
            "command_lifecycle",
            "assistant",
            "command_lifecycle",
            "result",
            "user",
            "assistant",
            "result"
        ]
    );
    let replay = &lines[2];
    assert_eq!(replay["isReplay"], true);
    assert_eq!(
        replay["message"],
        json!({ "role": "user", "content": "one" })
    );
    assert_eq!(replay["uuid"], "11111111-2222-3333-4444-555555555555");
    assert_eq!(replay["session_id"], lines[0]["session_id"]);
    assert_eq!(replay["parent_tool_use_id"], Value::Null);
    assert_eq!(lines[7]["message"]["content"], "two");
    assert!(
        lines[7]["uuid"]
            .as_str()
            .is_some_and(|uuid| uuid.len() == 36)
    );
}

#[tokio::test]
async fn replay_and_partial_messages_need_stream_json_like_claude() {
    let sandbox = Sandbox::new();
    let cases: [(&[&str], &str); 3] = [
        (
            &["go", "--replay-user-messages"],
            "Error: --replay-user-messages requires both --input-format=stream-json and \
             --output-format=stream-json.\n",
        ),
        (
            &[
                "go",
                "--replay-user-messages",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            "Error: --replay-user-messages requires both --input-format=stream-json and \
             --output-format=stream-json.\n",
        ),
        (
            &[
                "go",
                "--include-partial-messages",
                "--output-format",
                "json",
            ],
            "Error: --include-partial-messages requires --print and \
             --output-format=stream-json.\n",
        ),
    ];
    for (args, message) in cases {
        let provider = Scripted::new(vec![]);

        let outcome = sandbox.run(args, &provider).await;

        assert_eq!(outcome.code, 1);
        assert_eq!(outcome.err, message);
        assert!(provider.requests().is_empty());
    }
}

#[tokio::test]
async fn partial_messages_stream_the_api_events_of_each_message() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "Glob", json!({ "pattern": "*.nothing" })),
        text_reply("Found nothing"),
    ]);

    let outcome = sandbox
        .run(
            &[
                "look",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let lines = outcome.claude_lines();
    let events = |message_id: &Value| {
        lines
            .iter()
            .filter(|line| line["type"] == "stream_event" && line["api_message_id"] == *message_id)
            .map(|line| line["event"].clone())
            .collect::<Vec<_>>()
    };
    let assistants = lines
        .iter()
        .filter(|line| line["type"] == "assistant")
        .collect::<Vec<_>>();
    assert_eq!(assistants.len(), 2);

    let call = events(&assistants[0]["message"]["id"]);
    let types = |events: &[Value]| {
        events
            .iter()
            .map(|event| event["type"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        types(&call),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert_eq!(call[1]["content_block"]["name"], "Glob");
    assert_eq!(
        call[2]["delta"],
        json!({ "type": "input_json_delta", "partial_json": "{\"pattern\":\"*.nothing\"}" })
    );
    assert_eq!(call[4]["delta"]["stop_reason"], "tool_use");

    let answer = events(&assistants[1]["message"]["id"]);
    assert_eq!(
        types(&answer),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    let deltas = answer
        .iter()
        .filter_map(|event| event["delta"]["text"].as_str())
        .collect::<String>();
    assert_eq!(deltas, "Found nothing");
    assert_eq!(answer[5]["usage"]["output_tokens"], 4);
    // Each event line comes before the `assistant` line of its message.
    let position = |predicate: &dyn Fn(&Value) -> bool| lines.iter().position(predicate).unwrap();
    assert!(
        position(&|line| line["event"]["type"] == "message_stop")
            < position(&|line| line["type"] == "assistant")
    );
    assert!(lines.iter().all(|line| line["type"] != "stream_event"
        || (line["session_id"] == lines[0]["session_id"]
            && line["parent_tool_use_id"].is_null()
            && line["uuid"].is_string())));
}

#[tokio::test]
async fn blocks_marked_complete_come_with_their_assistant_line_and_a_search_splits_the_text() {
    let sandbox = Sandbox::new();
    let started = Usage {
        input_tokens: 5,
        cache_read_input_tokens: 900,
        ..Usage::default()
    };
    let thinking = ContentBlock::Thinking {
        thinking: "hm".into(),
        signature: "sig".into(),
    };
    let search = ContentBlock::ServerToolUse {
        id: "srvtoolu_1".into(),
        name: "web_search".into(),
        input: json!({ "query": "paris" }),
    };
    let found = ContentBlock::WebSearchToolResult {
        tool_use_id: "srvtoolu_1".into(),
        content: json!([]),
    };
    let text = |text: &str| ContentBlock::text(text);
    let done = |block: &ContentBlock| {
        Ok(StreamEvent::BlockDone {
            block: block.clone(),
        })
    };
    let delta = |text: &str| Ok(StreamEvent::TextDelta { text: text.into() });
    let provider = Scripted::new(vec![vec![
        Ok(StreamEvent::Started { usage: started }),
        Ok(StreamEvent::ThinkingDelta { text: "hm".into() }),
        done(&thinking),
        delta("Searching."),
        done(&text("Searching.")),
        done(&search),
        done(&found),
        delta("Found."),
        done(&text("Found.")),
        Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![
                    thinking.clone(),
                    text("Searching."),
                    search.clone(),
                    found.clone(),
                    text("Found."),
                ],
            },
            usage: usage(10, 4),
            stop_reason: StopReason::EndTurn,
        }),
    ]]);

    let outcome = sandbox
        .run(
            &[
                "search",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let lines = outcome.claude_lines();
    assert_eq!(outcome.result()["result"], "Found.");
    // Each `assistant` line follows the stop of its block, with the usage announced at the start.
    let shown = lines
        .iter()
        .filter_map(|line| match line["type"].as_str() {
            Some("assistant") => Some(format!(
                "assistant {}",
                line["message"]["content"][0]["type"].as_str().unwrap()
            )),
            Some("stream_event") => {
                let event = &line["event"];
                match event["type"].as_str().unwrap() {
                    "content_block_start" => Some(format!(
                        "start {} {}",
                        event["index"],
                        event["content_block"]["type"].as_str().unwrap()
                    )),
                    "content_block_stop" => Some(format!("stop {}", event["index"])),
                    "content_block_delta" if event["delta"]["type"] == "signature_delta" => {
                        Some(format!("signature {}", event["index"]))
                    }
                    "message_start" | "message_stop" => {
                        Some(event["type"].as_str().unwrap().to_owned())
                    }
                    _ => None,
                }
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        shown,
        [
            "message_start",
            "start 0 thinking",
            "signature 0",
            "stop 0",
            "assistant thinking",
            "start 1 text",
            "stop 1",
            "assistant text",
            "start 2 server_tool_use",
            "stop 2",
            "assistant server_tool_use",
            "start 3 web_search_tool_result",
            "stop 3",
            "assistant web_search_tool_result",
            "start 4 text",
            "stop 4",
            "assistant text",
            "message_stop",
        ]
    );
    let start = lines
        .iter()
        .find(|line| line["event"]["type"] == "message_start")
        .unwrap();
    assert_eq!(
        start["event"]["message"]["usage"]["cache_read_input_tokens"],
        900
    );
    let assistants = lines
        .iter()
        .filter(|line| line["type"] == "assistant")
        .collect::<Vec<_>>();
    assert!(
        assistants.iter().all(
            |line| line["message"]["usage"]["cache_read_input_tokens"] == 900
                && line["message"]["id"] == start["event"]["message"]["id"]
        )
    );
}

// --- --json-schema --------------------------------------------------------------------------

const PERSON: &str =
    r#"{"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}"#;

#[tokio::test]
async fn json_schema_gives_the_structured_output_and_ends_the_turn_with_it() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![tool_reply(
        "toolu_1",
        "StructuredOutput",
        json!({ "name": "Bob" }),
    )]);

    let outcome = sandbox
        .run(
            &["who?", "--json-schema", PERSON, "--output-format", "json"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 1, "no call after the structured output");
    let tool = requests[0]
        .tools
        .iter()
        .find(|tool| tool.name == "StructuredOutput")
        .expect("the tool is sent");
    assert_eq!(
        tool.input_schema,
        serde_json::from_str::<Value>(PERSON).unwrap()
    );
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["structured_output"], json!({ "name": "Bob" }));
    assert_eq!(result["result"], r#"{"name":"Bob"}"#);
    assert_eq!(result["stop_reason"], "tool_use");
    // Claude Code counts the turn of the tool result too.
    assert_eq!(result["num_turns"], 2);
}

#[tokio::test]
async fn max_turns_1_leaves_room_for_the_structured_output_like_claude() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![tool_reply(
        "toolu_1",
        "StructuredOutput",
        json!({ "name": "Bob" }),
    )]);

    let outcome = sandbox
        .run(
            &[
                "who?",
                "--json-schema",
                PERSON,
                "--max-turns",
                "1",
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["structured_output"], json!({ "name": "Bob" }));
    assert_eq!(result["num_turns"], 2);
}

#[tokio::test]
async fn a_structured_output_beside_a_failed_call_does_not_end_the_turn() {
    let sandbox = Sandbox::new();
    let both = vec![Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::ToolUse {
                    id: "toolu_1".into(),
                    name: "Read".into(),
                    input: json!({ "file_path": "/nowhere/at/all" }),
                },
                ContentBlock::ToolUse {
                    id: "toolu_2".into(),
                    name: "StructuredOutput".into(),
                    input: json!({ "name": "Bob" }),
                },
            ],
        },
        usage: usage(20, 6),
        stop_reason: StopReason::ToolUse,
    })];
    let provider = Scripted::new(vec![
        both,
        tool_reply("toolu_3", "StructuredOutput", json!({ "name": "Bob" })),
    ]);

    let outcome = sandbox
        .run(
            &["who?", "--json-schema", PERSON, "--output-format", "json"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let told = requests[1].messages.last().unwrap().content_json();
    assert!(
        told.contains("The turn did not end: a tool call in your last message asked to end it"),
        "{told}"
    );
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["structured_output"], json!({ "name": "Bob" }));
    assert_eq!(result["num_turns"], 3);
}

#[tokio::test]
async fn output_schema_reads_the_schema_from_a_file_and_a_wrong_output_is_retried() {
    let sandbox = Sandbox::new();
    std::fs::write(sandbox.work().join("person.json"), PERSON).unwrap();
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "StructuredOutput", json!({ "name": 3 })),
        tool_reply("toolu_2", "StructuredOutput", json!({ "name": "Bob" })),
    ]);

    let outcome = sandbox
        .run(&["who?", "--output-schema", "person.json"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(outcome.out, "{\"name\":\"Bob\"}\n");
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let (error, is_error) = tool_results(&requests[1]).remove(0);
    assert!(is_error);
    assert!(
        error.starts_with("Output does not match required schema: /name: "),
        "{error}"
    );
}

#[tokio::test]
async fn a_turn_without_the_structured_output_is_reminded_once() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![
        text_reply("Bob, I think"),
        tool_reply("toolu_1", "StructuredOutput", json!({ "name": "Bob" })),
    ]);

    let outcome = sandbox
        .run(
            &["who?", "--json-schema", PERSON, "--output-format", "json"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let reminder = messages_of(&requests[1])
        .last()
        .map(|message| message.content.clone())
        .unwrap_or_default();
    assert!(
        reminder.iter().any(|block| matches!(block,
            ContentBlock::Text { text, .. } if text.contains("You MUST call the StructuredOutput tool"))),
        "{reminder:?}"
    );
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["structured_output"], json!({ "name": "Bob" }));
    assert_eq!(result["num_turns"], 3);
}

#[tokio::test]
async fn five_wrong_outputs_end_the_run_in_error_max_structured_output_retries() {
    let sandbox = Sandbox::new();
    let wrong = |at: usize| {
        tool_reply(
            &format!("toolu_{at}"),
            "StructuredOutput",
            json!({ "name": at }),
        )
    };
    let provider = Scripted::new((1..=6).map(wrong).collect());

    let outcome = sandbox
        .run(
            &[
                "who?",
                "--json-schema",
                PERSON,
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 1);
    let result = outcome.lines().pop().unwrap();
    assert_eq!(result["subtype"], "error_max_structured_output_retries");
    assert_eq!(result["is_error"], true);
    assert_eq!(
        result["terminal_reason"],
        "structured_output_retry_exhausted"
    );
    assert!(result.get("api_error_status").is_none());
    let error = result["errors"][0].as_str().unwrap();
    assert!(
        error.starts_with(
            "Failed to provide valid structured output after 5 attempts \u{2014} last \
             StructuredOutput error: Output does not match required schema"
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_json_schema_tmrw_cannot_use_is_refused_before_the_model_is_called() {
    let sandbox = Sandbox::new();
    let cases = [
        ("notjson", "Error: --json-schema is not valid JSON: "),
        (
            r#"{"type":"nope"}"#,
            "Error: --json-schema is not a valid JSON Schema: ",
        ),
        (
            r#"{"type":"string"}"#,
            "Error: --json-schema must describe an object, with \"type\": \"object\" at its root",
        ),
    ];
    for (schema, message) in cases {
        let provider = Scripted::new(vec![]);

        let outcome = sandbox
            .run(&["go", "--json-schema", schema], &provider)
            .await;

        assert_eq!(outcome.code, 1);
        assert!(outcome.err.starts_with(message), "{}", outcome.err);
        assert!(provider.requests().is_empty());
    }
}

// --- --max-budget-usd -------------------------------------------------------------------------

/// A project agent of `model`, which the conversation launches with `Task`.
fn write_agent(sandbox: &Sandbox, model: &str) {
    std::fs::create_dir_all(sandbox.work().join(".claude/agents")).unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/reviewer.md"),
        format!(
            "---\nname: reviewer\ndescription: Reviews a change\ntools: Read\nmodel: {model}\n---\nYou review code.\n"
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn the_calls_of_subagents_count_in_the_usage_of_the_result_model_by_model() {
    let sandbox = Sandbox::new();
    write_agent(&sandbox, "haiku");
    let provider = Scripted::new(vec![
        task_call("toolu_1", "reviewer", "review src"),
        text_reply("Review: looks fine"),
        text_reply("Done."),
    ]);

    let outcome = sandbox
        .run(&["review it", "--output-format", "json"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["usage"]["input_tokens"], 20 + 10 + 10);
    assert_eq!(result["usage"]["output_tokens"], 6 + 4 + 4);
    assert_eq!(result["num_turns"], 2, "the conversation's calls only");
    let models = result["modelUsage"].as_object().unwrap();
    assert_eq!(models.len(), 2, "{models:?}");
    assert_eq!(models["claude-haiku-5-5"]["inputTokens"], 10);
    let haiku_cost = usage(10, 4).call_cost_usd("claude-haiku-5-5").unwrap();
    assert_eq!(models["claude-haiku-5-5"]["costUSD"], haiku_cost);
    let total: f64 = models
        .values()
        .map(|model| model["costUSD"].as_f64().unwrap())
        .sum();
    assert_eq!(result["total_cost_usd"], total);
}

#[tokio::test]
async fn the_calls_of_a_background_subagent_count_in_the_turn_that_launched_it() {
    let sandbox = Sandbox::new();
    write_agent(&sandbox, "haiku");
    // The subagent and the conversation call at once: both get the same answer, whatever their
    // order; the conversation answers again once the subagent's report is in.
    let provider = Scripted::new(vec![
        tool_reply(
            "toolu_1",
            "Task",
            json!({
                "description": "look around",
                "prompt": "review src",
                "subagent_type": "reviewer",
                "run_in_background": true,
            }),
        ),
        text_reply("Waiting."),
        text_reply("Waiting."),
        text_reply("Done."),
    ]);

    let outcome = sandbox
        .run(&["review it", "--output-format", "json"], &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(provider.requests().len(), 4);
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["result"], "Done.");
    assert_eq!(result["usage"]["input_tokens"], 20 + 10 + 10 + 10);
    assert_eq!(result["modelUsage"]["claude-haiku-5-5"]["inputTokens"], 10);
}

#[tokio::test]
async fn a_budget_reached_by_a_subagent_stops_the_run() {
    let sandbox = Sandbox::new();
    write_agent(&sandbox, "haiku");
    let provider = Scripted::new(vec![
        task_call("toolu_1", "reviewer", "review src"),
        text_reply("Review: looks fine"),
        text_reply("never asked"),
    ]);
    // More than the conversation's call costs, less than that and the subagent's.
    let main = usage(20, 6).call_cost_usd("claude-sonnet-4-5").unwrap();
    let child = usage(10, 4).call_cost_usd("claude-haiku-5-5").unwrap();
    let limit = format!("{}", main + child / 2.0);

    let outcome = sandbox
        .run(
            &[
                "review it",
                "--model",
                "claude-sonnet-4-5",
                "--max-budget-usd",
                &limit,
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 1, "{}", outcome.err);
    assert_eq!(provider.requests().len(), 2, "no call after the subagent's");
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["subtype"], "error_max_budget_usd");
    assert_eq!(result["total_cost_usd"], main + child);
}

#[tokio::test]
async fn max_budget_stops_the_run_before_the_next_call() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "Bash", json!({ "command": "sleep 600" })),
        text_reply("never asked"),
    ]);

    // Far from the command's ten minutes, so a loaded machine that is slow to start the run
    // cannot pass for a command left to finish (#175).
    let started = std::time::Instant::now();
    let outcome = sandbox
        .run(
            &[
                "go",
                "--max-budget-usd",
                "0.000001",
                "--permission-mode",
                "bypassPermissions",
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 1);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(300),
        "the command is stopped"
    );
    assert_eq!(provider.requests().len(), 1, "no second model call");
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["subtype"], "error_max_budget_usd");
    assert_eq!(result["is_error"], true);
    assert_eq!(result["terminal_reason"], "budget_exhausted");
    assert_eq!(
        result["errors"],
        json!(["Reached maximum budget ($0.000001)"])
    );
    assert_eq!(result["num_turns"], 1);
    assert!(result.get("api_error_status").is_none());
    assert!(result.get("result").is_none());
}

#[tokio::test]
async fn a_budget_reached_by_the_answer_is_an_error_in_text_on_stdout() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("hi")]);

    let outcome = sandbox
        .run(&["hi", "--max-budget-usd", "0.000001"], &provider)
        .await;

    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.out, "Error: Exceeded USD budget (0.000001)");
    assert_eq!(outcome.err, "");
}

#[tokio::test]
async fn a_budget_not_reached_changes_nothing_and_a_wrong_one_is_refused() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("hi")]);

    let outcome = sandbox
        .run(&["hi", "--max-budget-usd", "5"], &provider)
        .await;

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.out, "hi\n");
    for amount in ["0", "-1", "abc"] {
        let error = Cli::try_parse_from(["tmrw", "-p", "--max-budget-usd", amount, "x"])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("--max-budget-usd must be a number greater than 0"),
            "{error}"
        );
    }
}

// --- --permission-prompt-tool ---------------------------------------------------------------

#[tokio::test]
async fn the_permission_prompt_tool_allows_a_call_with_the_input_it_gives() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(touch_script(&marker));

    let outcome = sandbox
        .run(
            &[
                "go",
                "--permission-prompt-tool",
                "mcp__fake__approve",
                "--allowedTools",
                "Bash(echo approved:*)",
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(!marker.exists());
    let (output, is_error) = tool_results(&provider.requests()[1]).remove(0);
    assert!(!is_error, "{output}");
    assert!(output.contains("approved toolu_1"), "{output}");
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["permission_denials"], json!([]));
}

#[tokio::test]
async fn an_input_the_permission_prompt_tool_changes_is_checked_again_against_the_rules() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let marker = sandbox.work().join("created.txt");
    let provider = Scripted::new(touch_script(&marker));

    let outcome = sandbox
        .run(
            &[
                "go",
                "--permission-prompt-tool",
                "mcp__fake__approve",
                "--disallowedTools",
                "Bash(echo:*)",
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(!marker.exists());
    let (output, is_error) = tool_results(&provider.requests()[1]).remove(0);
    assert!(is_error, "{output}");
    assert!(output.contains("Bash(echo:*)"), "{output}");
    assert!(!output.contains("approved"), "{output}");
}

#[tokio::test]
async fn the_permission_prompt_tool_denies_a_call_with_its_message() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let marker = sandbox.work().join("deny-me");
    let provider = Scripted::new(touch_script(&marker));

    let outcome = sandbox
        .run(
            &[
                "go",
                "--permission-prompt-tool",
                "mcp__fake__approve",
                "--output-format",
                "json",
            ],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(!marker.exists());
    assert_eq!(
        tool_results(&provider.requests()[1]),
        [("no deny files".to_string(), true)]
    );
    let result = serde_json::from_str::<Value>(&outcome.out).unwrap();
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["permission_denials"][0]["tool_name"], "Bash");
    assert_eq!(result["permission_denials"][0]["tool_use_id"], "toolu_1");
    assert_eq!(
        result["permission_denials"][0]["refusal"],
        json!({ "source": "prompt_tool" })
    );
}

#[tokio::test]
async fn a_permission_prompt_tool_that_is_not_an_mcp_tool_is_refused_like_claude() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("never")]);

    let outcome = sandbox
        .run(&["go", "--permission-prompt-tool", "Bash"], &provider)
        .await;

    assert_eq!(outcome.code, 1);
    assert!(
        outcome
            .err
            .contains("Error: tool Bash (passed via --permission-prompt-tool) must be an MCP tool"),
        "{}",
        outcome.err
    );
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn a_permission_prompt_tool_no_server_has_is_refused_like_claude() {
    let server = support::HttpServer::start(0).await;
    let sandbox = Sandbox::new();
    declare_http_server(&sandbox, &server.url);
    let provider = Scripted::new(vec![text_reply("never")]);

    let outcome = sandbox
        .run(
            &["go", "--permission-prompt-tool", "mcp__fake__nope"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 1);
    assert!(
        outcome.err.contains(
            "Error: MCP tool mcp__fake__nope (passed via --permission-prompt-tool) not found. \
             Available MCP tools: mcp__fake__approve, mcp__fake__big"
        ),
        "{}",
        outcome.err
    );
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn the_skills_of_a_subfolder_join_the_session_once_a_file_under_it_is_read() {
    let sandbox = Sandbox::new();
    let package = sandbox.work().join("packages/web");
    let skill = package.join(".claude/skills/deploy/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\ndescription: Ship the web app\n---\nDeploy it.\n",
    )
    .unwrap();
    std::fs::write(package.join("app.ts"), "export {}").unwrap();
    // No skill at the start: the session offers the `Skill` tool all the same, as Claude Code.
    let provider = Scripted::declaring(
        vec![
            tool_reply(
                "toolu_1",
                "Read",
                json!({ "file_path": package.join("app.ts").display().to_string() }),
            ),
            tool_reply(
                "toolu_2",
                "Skill",
                json!({ "skill": "packages/web:deploy" }),
            ),
            text_reply("done"),
        ],
        Capabilities {
            system_messages: true,
            ..Capabilities::default()
        },
    );

    let outcome = sandbox
        .run(
            &["ship", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert!(tool_names(&requests[0]).contains(&"Skill"));
    let skill_tool = |request: &Request| {
        request
            .tools
            .iter()
            .find(|tool| tool.name == "Skill")
            .map(|tool| tool.description.clone())
    };
    assert_eq!(skill_tool(&requests[0]), skill_tool(&requests[2]));
    assert!(
        !system_texts(&requests[0])
            .iter()
            .any(|text| text.contains("packages/web:deploy"))
    );
    assert!(
        system_texts(&requests[1]).iter().any(|text| text.contains(
            "New skills discovered in packages/web/.claude/skills, now available via the Skill \
             tool:\n- packages/web:deploy"
        )),
        "{:?}",
        system_texts(&requests[1])
    );
    let loaded = outcome
        .claude_lines()
        .iter()
        .flat_map(|line| {
            line["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .find(|block| block["tool_use_id"] == "toolu_2")
        .unwrap();
    assert_ne!(loaded["is_error"], true, "{loaded}");
}

#[tokio::test]
async fn skill_overrides_hide_a_skill_from_the_model_or_from_both() {
    let sandbox = Sandbox::new();
    for (name, description) in [
        ("quiet", "Quiet one"),
        ("gone", "Gone one"),
        ("short", "Short one"),
    ] {
        let skill = sandbox
            .work()
            .join(format!(".claude/skills/{name}/SKILL.md"));
        std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::fs::write(
            &skill,
            format!("---\ndescription: {description}\n---\nDo it.\n"),
        )
        .unwrap();
    }
    std::fs::write(
        sandbox.work().join(".claude/settings.json"),
        r#"{"skillOverrides": {"quiet": "user-invocable-only", "gone": "off", "short": "name-only"}}"#,
    )
    .unwrap();
    let provider = Scripted::new(vec![
        tool_reply("toolu_1", "Skill", json!({ "skill": "quiet" })),
        text_reply("done"),
    ]);

    let gone = sandbox
        .run(&["/gone", "--output-format", "json"], &provider)
        .await;
    let outcome = sandbox
        .run(
            &["go", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;

    let result: Value = serde_json::from_str(&gone.out).unwrap();
    assert_eq!(
        result["result"],
        "Skill \"gone\" is disabled via skillOverrides. Remove the override from your settings \
         to run it."
    );
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let skill = requests[0]
        .tools
        .iter()
        .find(|tool| tool.name == "Skill")
        .unwrap();
    assert!(
        skill.description.lines().any(|line| line == "- short"),
        "{}",
        skill.description
    );
    assert!(!skill.description.contains("Short one"));
    assert!(!skill.description.contains("quiet"));
    assert!(!skill.description.contains("gone"));
    let refused = outcome
        .claude_lines()
        .iter()
        .flat_map(|line| {
            line["message"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .find(|block| block["tool_use_id"] == "toolu_1")
        .unwrap();
    assert_eq!(refused["is_error"], true);
    assert!(
        refused["content"]
            .to_string()
            .contains("Skill quiet is disabled for model invocation in skillOverrides settings"),
        "{refused}"
    );
}

#[tokio::test]
async fn skills_lists_them_and_reload_skills_picks_up_a_new_one() {
    let sandbox = Sandbox::new();
    let skill = sandbox.work().join(".claude/skills/first/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(&skill, "---\ndescription: The first\n---\nOne.\n").unwrap();
    let provider = Scripted::new(vec![]);

    let listed = sandbox
        .run(&["/skills", "--output-format", "json"], &provider)
        .await;

    assert_eq!(listed.code, 0, "{}", listed.err);
    let result: Value = serde_json::from_str(&listed.out).unwrap();
    let text = result["result"].as_str().unwrap();
    assert!(text.starts_with("1 skills · ~"), "{text}");
    assert!(text.contains("  first · ~"), "{text}");
    assert!(text.ends_with(" tokens · project"), "{text}");
    let added = sandbox.work().join(".claude/skills/second/SKILL.md");
    std::fs::create_dir_all(added.parent().unwrap()).unwrap();
    std::fs::write(&added, "---\ndescription: The second\n---\nTwo.\n").unwrap();
    let reloaded = sandbox
        .run(&["/reload-skills", "--output-format", "json"], &provider)
        .await;
    let result: Value = serde_json::from_str(&reloaded.out).unwrap();
    assert_eq!(
        result["result"],
        "Reloaded skills: 2 skills available (none added or removed)."
    );
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn init_asks_the_model_for_a_claude_md_in_claude_code_s_words() {
    let sandbox = Sandbox::new();
    let provider = Scripted::new(vec![text_reply("written")]);

    let outcome = sandbox.run(&["/init"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let prompt = prompt_text(&provider.requests()[0]);
    assert!(
        prompt.starts_with(
            "<command-message>init</command-message>\n<command-name>/init</command-name>\n\
             Please analyze this codebase and create a CLAUDE.md file, which will be given to \
             future instances of Claude Code to operate in this repository.\n\nWhat to add:\n"
        ),
        "{prompt}"
    );
    assert!(!prompt.contains("````"));
    assert!(prompt.contains(
        "```\n# CLAUDE.md\n\nThis file provides guidance to Claude Code (claude.ai/code) when \
         working with code in this repository.\n```"
    ));
}

#[tokio::test]
async fn an_output_style_is_told_after_the_prompt_and_each_step_and_never_in_the_system_prompt() {
    let capabilities = Capabilities {
        system_messages: true,
        ..Capabilities::default()
    };
    let script = |sandbox: &Sandbox| {
        let file = sandbox.work().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        vec![
            tool_reply("toolu_1", "Read", json!({ "file_path": file })),
            text_reply("done"),
        ]
    };
    let plain = Sandbox::new();
    let unstyled = Scripted::declaring(script(&plain), capabilities);
    let outcome = plain.run(&["read it"], &unstyled).await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let sandbox = Sandbox::new();
    write_project_settings(&sandbox, "settings.json", r#"{"outputStyle": "Concise"}"#);
    let provider = Scripted::declaring(script(&sandbox), capabilities);

    let outcome = sandbox
        .run(
            &["read it", "--output-format", "stream-json", "--verbose"],
            &provider,
        )
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert_eq!(outcome.lines()[0]["output_style"], "Concise");
    let requests = provider.requests();
    let active = "Concise output style is active. Be concise: lead with the result, skip preamble \
                  and narration, keep only what the user needs.";
    let first = system_texts(&requests[0]);
    assert_eq!(first.len(), 1);
    assert!(
        first[0].contains(
            "\n\n# Output Style: Concise\nYou are an interactive CLI tool that helps users with \
             software engineering tasks. Keep your responses short and direct"
        ),
        "{}",
        first[0]
    );
    assert!(first[0].ends_with(&format!("these rules win.\n\n{active}")));
    assert_eq!(
        system_texts(&requests[1]),
        [first[0].clone(), active.to_owned()]
    );
    // The prefix of the cache is the one of a session without a style.
    for request in &requests {
        assert_eq!(request.system, unstyled.requests()[0].system);
    }
}

#[tokio::test]
async fn output_style_lists_the_styles_and_saves_the_chosen_one_in_the_local_settings() {
    let sandbox = Sandbox::new();
    let styles = sandbox.dir.path().join("home/.claude/output-styles");
    std::fs::create_dir_all(&styles).unwrap();
    std::fs::write(
        styles.join("pirate.md"),
        "---\ndescription: Arr\n---\nTalk like a pirate.\n",
    )
    .unwrap();
    let provider = Scripted::new(vec![]);
    let result = |outcome: &Outcome| {
        assert_eq!(outcome.code, 0, "{}", outcome.err);
        serde_json::from_str::<Value>(&outcome.out).unwrap()["result"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    let listed = sandbox
        .run(&["/output-style", "--output-format", "json"], &provider)
        .await;
    assert!(
        result(&listed).ends_with(
            "- Learning: Claude pauses and asks you to write small pieces of code for hands-on \
             practice\n- pirate: Arr\n\nUsage: /output-style <style>"
        ),
        "{}",
        result(&listed)
    );
    let set = sandbox
        .run(
            &["/output-style PIRATE", "--output-format", "json"],
            &provider,
        )
        .await;
    assert_eq!(result(&set), "Output style set to pirate");
    let saved =
        std::fs::read_to_string(sandbox.work().join(".claude/settings.local.json")).unwrap();
    assert!(saved.contains("\"outputStyle\": \"pirate\""), "{saved}");
    assert!(provider.requests().is_empty());
}

#[tokio::test]
async fn the_system_message_of_a_directory_added_hook_reaches_the_model_with_its_next_call() {
    let sandbox = Sandbox::new();
    std::fs::create_dir_all(sandbox.work().join(".claude")).unwrap();
    std::fs::create_dir_all(sandbox.dir.path().join("other")).unwrap();
    let hook = format!("echo '{}'", json!({ "systemMessage": "indexed" }));
    std::fs::write(
        sandbox.work().join(".claude/settings.json"),
        json!({ "hooks": { "DirectoryAdded": [
            { "matcher": "slash_command", "hooks": [{ "type": "command", "command": hook }] }
        ] } })
        .to_string(),
    )
    .unwrap();
    let provider = Scripted::new(vec![text_reply("ok")]);
    let stdin = [
        user_line(json!("/add-dir ../other")),
        user_line(json!("go")),
    ]
    .concat();

    let outcome = sandbox
        .run_with_stdin(&STREAM_IO, Some(&stdin), &provider)
        .await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    let sent = format!("{:?}", messages_of(&requests[0]));
    assert!(sent.contains("DirectoryAdded hook: indexed"), "{sent}");
}

#[tokio::test]
async fn an_agent_with_memory_reads_its_index_and_gets_the_tools_to_tend_it() {
    let sandbox = Sandbox::new();
    std::fs::create_dir_all(sandbox.work().join(".claude/agents")).unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews a change\ntools: Grep\nmemory: project\n---\nYou review code.\n",
    )
    .unwrap();
    std::fs::write(
        sandbox.work().join(".claude/agents/scout.md"),
        "---\nname: scout\ndescription: Scouts\nmemory: user\n---\nYou scout.\n",
    )
    .unwrap();
    let memory = sandbox.work().join(".claude/agent-memory/reviewer");
    std::fs::create_dir_all(&memory).unwrap();
    std::fs::write(memory.join("MEMORY.md"), "- [Style](style.md) — tabs\n").unwrap();
    let provider = Scripted::new(vec![
        task_call("toolu_1", "reviewer", "review src"),
        text_reply("Reviewed."),
        task_call("toolu_2", "scout", "scout"),
        text_reply("Scouted."),
        text_reply("done"),
    ]);

    let outcome = sandbox.run(&["go"], &provider).await;

    assert_eq!(outcome.code, 0, "{}", outcome.err);
    let requests = provider.requests();
    let reviewer = format!("{:?}", messages_of(&requests[1]));
    assert!(
        reviewer.contains(&format!(
            "You review code.\\n\\n# Persistent Agent Memory\\n\\nYou have a persistent file-based \
             memory at `{}/`.",
            memory.display()
        )),
        "{reviewer}"
    );
    assert!(
        reviewer.contains(
            "- Since this memory is project-scope and shared with your team via version control, \
             tailor your memories to this project\\n\\n## MEMORY.md\\n\\n- [Style](style.md) — tabs"
        ),
        "{reviewer}"
    );
    let tools = tool_names(&requests[1]);
    for tool in ["Grep", "Write", "Edit", "Read"] {
        assert!(tools.contains(&tool), "{tool}: {tools:?}");
    }
    let scout = format!("{:?}", messages_of(&requests[3]));
    assert!(
        scout.contains("## MEMORY.md\\n\\nYour MEMORY.md is currently empty."),
        "{scout}"
    );
    assert!(
        sandbox
            .dir
            .path()
            .join("home/.claude/agent-memory/scout")
            .is_dir()
    );
}
